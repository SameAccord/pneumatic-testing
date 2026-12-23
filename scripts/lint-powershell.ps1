# Lints the repository's PowerShell scripts with PSScriptAnalyzer: every error-level rule, and
# the warnings that are bugs rather than style. Run by CI (Helper scripts job) and by
# scripts/check.sh where PSScriptAnalyzer is installed.
#
#   pwsh -File scripts/lint-powershell.ps1
#
# The warnings kept are the ones that hide a script that never worked: a variable set and never
# used (ocr-timing.ps1 built its arguments into $runArgs and passed the empty automatic $args),
# an assignment to an automatic variable, and a parameter that is declared but never read.
$ErrorActionPreference = "Stop"
Set-Location (Join-Path $PSScriptRoot "..")
Import-Module PSScriptAnalyzer

$files = git ls-files '*.ps1' | Where-Object { $_ }
$bugs = @(
    'PSUseDeclaredVarsMoreThanAssignments',
    'PSAvoidAssignmentToAutomaticVariable',
    'PSReviewUnusedParameter'
)
$found = foreach ($f in $files) {
    Invoke-ScriptAnalyzer -Path $f -Severity Error
    Invoke-ScriptAnalyzer -Path $f -IncludeRule $bugs
}
$found = @($found | Sort-Object ScriptPath, Line, RuleName -Unique)
foreach ($d in $found) {
    Write-Output ("{0}:{1}: {2} [{3}] {4}" -f $d.ScriptPath, $d.Line, $d.Severity, $d.RuleName, $d.Message)
}
Write-Output ("{0} script(s), {1} finding(s)" -f @($files).Count, $found.Count)
if ($found.Count -gt 0) { exit 1 }
