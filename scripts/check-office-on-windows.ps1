# Checks the parts of Pneumatic's file support that only a Windows PC with Office can check:
#   1. every example script (Word, Excel, PDF, HL7, FHIR, C-CDA, Markdown, JSON, XML, HTML)
#   2. OCR of a scanned PDF (Windows' own OCR engine)
#   3. the files Pneumatic wrote, opened in real Word and Excel
#   4. the two file lines that need a browser: saving a download, and comparing a file with
#      a table on the page (against the demo server, in Chrome or Edge)
# Every name and number in the files is made up.
#
# Run from the repository folder, in PowerShell:
#   powershell -ExecutionPolicy Bypass -File scripts\check-office-on-windows.ps1
#
# Each part prints PASS or FAIL with what it saw; the last line counts them. Word and Excel are
# started hidden and closed again; nothing is saved over a file. Skip a part with -SkipOffice,
# -SkipBrowser or -SkipOcr.

param(
    [switch]$SkipOffice,
    [switch]$SkipBrowser,
    [switch]$SkipOcr
)

$ErrorActionPreference = "Stop"
Set-Location (Join-Path $PSScriptRoot "..")
$script:passed = 0
$script:failed = 0
$script:notes = @()

function Report([string]$what, [bool]$ok, [string]$detail) {
    if ($ok) {
        $script:passed++
        Write-Host ("PASS  {0}  {1}" -f $what, $detail) -ForegroundColor Green
    } else {
        $script:failed++
        $script:notes += "$what - $detail"
        Write-Host ("FAIL  {0}  {1}" -f $what, $detail) -ForegroundColor Red
    }
}

function Run-Scripts([string]$folder, [string[]]$extra) {
    $out = & .\target\release\pneumatic-script.exe $folder @extra 2>&1 | Out-String
    $summary = ($out -split "`n" | Where-Object { $_ -match '\d+ passed, \d+ failed' } | Select-Object -Last 1)
    $failLines = ($out -split "`n" | Where-Object { $_ -match '^\s+FAIL\s|step "' }) -join "`n"
    $ok = ($LASTEXITCODE -eq 0) -and ($summary -match ' 0 failed')
    Report "scripts in $folder" $ok ("{0}`n{1}" -f $summary.Trim(), $failLines)
}

Write-Host "Building the script runner and the demo server (release)..."
cargo build --release -p pneumatic-runner --bin pneumatic-script
if ($LASTEXITCODE -ne 0) { throw "the build failed" }
cargo build --release --example demo_server
if ($LASTEXITCODE -ne 0) { throw "the demo server build failed" }

# 1. The example scripts: the same 25 tests that pass on Linux.
Remove-Item -Recurse -Force test-scripts\office\out -ErrorAction SilentlyContinue
Run-Scripts "test-scripts\office" @()

# 2. OCR of a scanned lab report.
if (-not $SkipOcr) {
    Remove-Item -Recurse -Force test-scripts\office-windows\out -ErrorAction SilentlyContinue
    Run-Scripts "test-scripts\office-windows" @()
}

# 3. Real Word and Excel open what Pneumatic wrote, with nothing to repair.
if (-not $SkipOffice) {
    $out = Resolve-Path test-scripts\office\out
    $word = $null
    $excel = $null
    try {
        $word = New-Object -ComObject Word.Application
        $word.Visible = $false
        $word.DisplayAlerts = 0
        foreach ($f in Get-ChildItem -Recurse $out -Filter *.docx) {
            try {
                # read-only, no conversion prompt; a file Word has to repair fails to open here
                $doc = $word.Documents.Open($f.FullName, $false, $true, $false)
                $text = $doc.Content.Text
                $left = [regex]::Matches($text, '\{\{[^}]+\}\}').Count
                $tables = $doc.Tables.Count
                $doc.Close(0)
                Report "Word opens $($f.Name)" ($left -eq 0) ("{0} characters, {1} table(s), {2} placeholder(s) left" -f $text.Length, $tables, $left)
            } catch {
                Report "Word opens $($f.Name)" $false $_.Exception.Message
            }
        }
    } catch {
        Report "Word" $false ("Word could not be started: " + $_.Exception.Message)
    } finally {
        if ($word) { $word.Quit(); [void][Runtime.InteropServices.Marshal]::ReleaseComObject($word) }
    }
    try {
        $excel = New-Object -ComObject Excel.Application
        $excel.Visible = $false
        $excel.DisplayAlerts = $false
        foreach ($f in Get-ChildItem -Recurse $out -Filter *.xlsx) {
            try {
                $wb = $excel.Workbooks.Open($f.FullName, 0, $true)
                $sheet = $wb.Worksheets.Item(1)
                $rows = $sheet.UsedRange.Rows.Count
                $a1 = $sheet.Range("A1").Text
                $wb.Close($false)
                Report "Excel opens $($f.Name)" ($rows -gt 0) ("{0} rows used, A1 shows '{1}'" -f $rows, $a1)
            } catch {
                Report "Excel opens $($f.Name)" $false $_.Exception.Message
            }
        }
        # the CSV files open with their accents intact (Excel reads a CSV with no mark as
        # Windows-1252; Pneumatic marks one with accents as UTF-8)
        foreach ($f in Get-ChildItem -Recurse $out -Filter *.csv) {
            try {
                $wb = $excel.Workbooks.Open($f.FullName, 0, $true)
                $text = ($wb.Worksheets.Item(1).UsedRange.Value2 | Out-String)
                $wb.Close($false)
                Report "Excel opens $($f.Name)" (-not ($text -match 'Ã')) "no garbled accents"
            } catch {
                Report "Excel opens $($f.Name)" $false $_.Exception.Message
            }
        }
    } catch {
        Report "Excel" $false ("Excel could not be started: " + $_.Exception.Message)
    } finally {
        if ($excel) { $excel.Quit(); [void][Runtime.InteropServices.Marshal]::ReleaseComObject($excel) }
    }
}

# 4. Saving a download and comparing a file with a table on the page.
if (-not $SkipBrowser) {
    $server = Start-Process -FilePath .\target\release\examples\demo_server.exe -ArgumentList "127.0.0.1:8098" -PassThru -WindowStyle Hidden
    try {
        Start-Sleep -Seconds 2
        Remove-Item -Recurse -Force test-scripts\office-browser\out -ErrorAction SilentlyContinue
        Run-Scripts "test-scripts\office-browser" @("--base-url", "http://127.0.0.1:8098")
    } finally {
        Stop-Process -Id $server.Id -ErrorAction SilentlyContinue
    }
}

Write-Host ""
Write-Host ("{0} passed, {1} failed" -f $script:passed, $script:failed)
if ($script:failed -gt 0) {
    Write-Host "Failed:"
    $script:notes | ForEach-Object { Write-Host "  $_" }
    exit 1
}
