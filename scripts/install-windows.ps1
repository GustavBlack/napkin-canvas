#Requires -Version 7.0
param(
    [ValidateSet('install', 'rollback', 'uninstall')]
    [string]$Action = 'install',
    [string]$ZipPath = '',
    [string]$ExpectedSha256 = '',
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA 'Programs\NapkinCanvas'),
    [switch]$NoPathUpdate
)
$ErrorActionPreference = 'Stop'

function Update-UserPath([string]$dir, [bool]$add) {
    if ($NoPathUpdate) { return }
    $current = [Environment]::GetEnvironmentVariable('Path', 'User')
    $parts = @()
    if ($current) { $parts = $current -split ';' | Where-Object { $_.Trim().Length -gt 0 } }
    $norm = $dir.TrimEnd('\')
    if ($add) {
        $exists = $parts | Where-Object { $_.TrimEnd('\').Equals($norm, [StringComparison]::OrdinalIgnoreCase) }
        if (!$exists) {
            $next = (@($parts) + @($norm)) -join ';'
            [Environment]::SetEnvironmentVariable('Path', $next, 'User')
        }
    } else {
        $kept = @($parts | Where-Object { -not $_.TrimEnd('\').Equals($norm, [StringComparison]::OrdinalIgnoreCase) })
        [Environment]::SetEnvironmentVariable('Path', ($kept -join ';'), 'User')
    }
}

$targetExe = Join-Path $InstallDir 'napkin.exe'
$backupExe = Join-Path $InstallDir 'napkin.exe.prev'

if ($Action -eq 'install') {
    if (!$ZipPath -or !(Test-Path -LiteralPath $ZipPath -PathType Leaf)) {
        throw "Provide -ZipPath pointing to the portable napkin-windows-x64-*.zip archive."
    }
    if ($ExpectedSha256) {
        $actual = (Get-FileHash -LiteralPath $ZipPath -Algorithm SHA256).Hash
        if (!$actual.Equals($ExpectedSha256, [StringComparison]::OrdinalIgnoreCase)) {
            throw "SHA-256 mismatch: expected $ExpectedSha256, got $actual"
        }
    }
    $stage = Join-Path ([IO.Path]::GetTempPath()) ('napkin-install-' + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $stage -Force | Out-Null
    try {
        Expand-Archive -LiteralPath $ZipPath -DestinationPath $stage -Force
        $stagedExe = Join-Path $stage 'napkin.exe'
        if (!(Test-Path -LiteralPath $stagedExe)) { throw "Archive does not contain napkin.exe" }
        New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
        if (Test-Path -LiteralPath $targetExe) {
            try {
                Move-Item -LiteralPath $targetExe -Destination $backupExe -Force
            } catch {
                throw "Cannot replace running napkin.exe at $targetExe. Close Napkin Canvas and retry."
            }
        }
        try {
            Copy-Item -LiteralPath $stagedExe -Destination $targetExe -Force
            foreach ($doc in @('LICENSE', 'THIRD-PARTY-NOTICES.md', 'README.md', 'INSTALL-WINDOWS.txt')) {
                $src = Join-Path $stage $doc
                if (Test-Path -LiteralPath $src) { Copy-Item -LiteralPath $src -Destination (Join-Path $InstallDir $doc) -Force }
            }
        } catch {
            if (Test-Path -LiteralPath $backupExe) { Move-Item -LiteralPath $backupExe -Destination $targetExe -Force }
            throw
        }
        Update-UserPath $InstallDir $true
        Write-Output "Installed napkin.exe to $targetExe"
    } finally {
        Remove-Item -LiteralPath $stage -Recurse -Force -ErrorAction SilentlyContinue
    }
} elseif ($Action -eq 'rollback') {
    if (!(Test-Path -LiteralPath $backupExe)) { throw "No backup binary found at $backupExe" }
    Move-Item -LiteralPath $backupExe -Destination $targetExe -Force
    Write-Output "Rolled back napkin.exe from $backupExe"
} elseif ($Action -eq 'uninstall') {
    Update-UserPath $InstallDir $false
    foreach ($f in @('napkin.exe', 'napkin.exe.prev', 'LICENSE', 'THIRD-PARTY-NOTICES.md', 'README.md', 'INSTALL-WINDOWS.txt')) {
        $p = Join-Path $InstallDir $f
        if (Test-Path -LiteralPath $p) { Remove-Item -LiteralPath $p -Force }
    }
    if ((Test-Path -LiteralPath $InstallDir) -and (Get-ChildItem -LiteralPath $InstallDir).Count -eq 0) {
        Remove-Item -LiteralPath $InstallDir -Force
    }
    Write-Output "Uninstalled Napkin Canvas from $InstallDir (user boards and ~/.napkin preserved)."
}
