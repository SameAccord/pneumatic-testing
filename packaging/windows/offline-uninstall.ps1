<#
.SYNOPSIS
    Removes a Pneumatic install made by install.ps1 (the offline bundle).

.DESCRIPTION
    Deletes the files install.ps1 copied (bin, docs, licenses, sbom, examples and the files
    next to them) and takes the bin folder off PATH. Other files in the folder (test output,
    saved sign-ins) are left, and so are the folder and this script.

.PARAMETER Destination
    The install folder (default: the folder this script is in).

.PARAMETER AllUsers
    The install was made with -AllUsers (machine PATH; needs an elevated console).
#>
[CmdletBinding()]
param(
    [string] $Destination = $PSScriptRoot,
    [switch] $AllUsers
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$Destination = (Resolve-Path $Destination).Path
if (-not (Test-Path (Join-Path $Destination 'bin\pneumatic-doctor.exe'))) {
    throw "$Destination does not look like a Pneumatic install (no bin\pneumatic-doctor.exe)"
}
$bin = Join-Path $Destination 'bin'
$scope = if ($AllUsers) { 'Machine' } else { 'User' }
$current = [Environment]::GetEnvironmentVariable('Path', $scope)
$all = @($current -split ';')
if ($all -contains $bin) {
    [Environment]::SetEnvironmentVariable('Path', (($all | Where-Object { $_ -ne $bin }) -join ';'), $scope)
}

foreach ($d in 'bin', 'docs', 'licenses', 'sbom', 'examples') {
    $p = Join-Path $Destination $d
    if (Test-Path $p) { Remove-Item -Recurse -Force $p }
}
foreach ($f in 'VERSION.txt', 'SHA256SUMS.txt') {
    $p = Join-Path $Destination $f
    if (Test-Path $p) { Remove-Item -Force $p }
}
Write-Host "Removed Pneumatic from $Destination and the $($scope.ToLower()) PATH."
Write-Host "Delete $Destination\uninstall.ps1 (and the folder) by hand if nothing else is in it."
