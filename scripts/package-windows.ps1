#Requires -Version 7.0
param(
    [string]$Version = "0.2.0-windows",
    [switch]$SkipBuild
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location -LiteralPath $root

$exe = Join-Path $root 'target\release\napkin.exe'
if (!$SkipBuild) {
    $blood = Join-Path $env:LOCALAPPDATA 'Programs\Blood\bin\blood.exe'
    if (!(Test-Path -LiteralPath $blood)) { $blood = 'blood' }
    $env:BLOOD_DEV_JIT = '0'
    New-Item -ItemType Directory -Path (Split-Path -Parent $exe) -Force | Out-Null
    & $blood build --release pkg/napkin -o $exe
    if ($LASTEXITCODE -ne 0) { throw "Release build failed" }
}
if (!(Test-Path -LiteralPath $exe)) { throw "Missing $exe" }

$outDir = Join-Path $root 'target\release-files'
$stage = Join-Path $outDir "napkin-windows-x64-$Version"
if (Test-Path -LiteralPath $stage) { Remove-Item -LiteralPath $stage -Recurse -Force }
New-Item -ItemType Directory -Path $stage -Force | Out-Null

Copy-Item -LiteralPath $exe -Destination (Join-Path $stage 'napkin.exe')
Copy-Item -LiteralPath (Join-Path $root 'LICENSE') -Destination (Join-Path $stage 'LICENSE')
Copy-Item -LiteralPath (Join-Path $root 'THIRD-PARTY-NOTICES.md') -Destination (Join-Path $stage 'THIRD-PARTY-NOTICES.md')
Copy-Item -LiteralPath (Join-Path $root 'README.md') -Destination (Join-Path $stage 'README.md')
Copy-Item -LiteralPath (Join-Path $root 'scripts\install-windows.ps1') -Destination (Join-Path $stage 'install-windows.ps1')

$notes = @"
Napkin Canvas for Windows x64 ($Version)
========================================

Status: Unsigned portable build (no Authenticode signature).
Requirements: Windows 11 x64 (stock system DLLs only; Direct3D 11 with automatic CPU fallback).
No WSL, Bash, Electron, WebView, or development compiler is required.

Install (per-user, no admin required):
  pwsh -File install-windows.ps1 -Action install -ZipPath napkin-windows-x64-$Version.zip

Update (keeps previous binary as napkin.exe.prev for rollback):
  pwsh -File install-windows.ps1 -Action install -ZipPath <new-zip>

Rollback:
  pwsh -File install-windows.ps1 -Action rollback

Uninstall (preserves your boards and ~/.napkin):
  pwsh -File install-windows.ps1 -Action uninstall
"@
Set-Content -LiteralPath (Join-Path $stage 'INSTALL-WINDOWS.txt') -Value $notes -NoNewline

$zipPath = Join-Path $outDir "napkin-windows-x64-$Version.zip"
if (Test-Path -LiteralPath $zipPath) { Remove-Item -LiteralPath $zipPath -Force }
Compress-Archive -Path (Join-Path $stage '*') -DestinationPath $zipPath -CompressionLevel Optimal

$zipHash = (Get-FileHash -LiteralPath $zipPath -Algorithm SHA256).Hash.ToLowerInvariant()
$exeHash = (Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash.ToLowerInvariant()
$sums = "$zipHash  napkin-windows-x64-$Version.zip`n$exeHash  napkin.exe`n"
Set-Content -LiteralPath (Join-Path $outDir 'SHA256SUMS.txt') -Value $sums -NoNewline

Write-Output "Packaged: $zipPath"
Write-Output "SHA256 (zip): $zipHash"
Write-Output "SHA256 (exe): $exeHash"
