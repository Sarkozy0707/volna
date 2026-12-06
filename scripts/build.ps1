param([switch]$Test)
$ErrorActionPreference = 'Stop'
$projectRoot = Split-Path -Parent $PSScriptRoot
Push-Location -LiteralPath $projectRoot
try {
    # Native GNU tools may not support Cyrillic paths. Keep generated objects in
    # an ASCII cache without moving or copying the source project.
    if (-not $env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR = Join-Path $env:LOCALAPPDATA 'VolnaBuild\target' }
    if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
        $portableRust = if ($env:VOLNA_TOOLCHAIN) { $env:VOLNA_TOOLCHAIN } else { 'D:\SocialLeadRustBuild\toolchain\bin' }
        if (-not (Test-Path -LiteralPath (Join-Path $portableRust 'cargo.exe'))) { throw 'Install trusted Rust 1.92.0 or set VOLNA_TOOLCHAIN to its bin directory (MSRV 1.92).' }
        $env:PATH = $portableRust + ';' + $env:PATH
    }
    if ($env:VOLNA_MINGW) { $env:PATH = $env:VOLNA_MINGW + ';' + $env:PATH }
    elseif (Test-Path -LiteralPath 'D:\SocialLeadRustBuild\mingw\mingw64\bin\gcc.exe') { $env:PATH = 'D:\SocialLeadRustBuild\mingw\mingw64\bin;' + $env:PATH }
    if ($Test) { & cargo test --release --locked; if ($LASTEXITCODE -ne 0) { throw 'Tests failed' } }
    & cargo build --release --locked --bin volna
    if ($LASTEXITCODE -ne 0) { throw 'Build failed' }
    $cargoCache = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
    & (Join-Path $PSScriptRoot 'stage_webview2_loader.ps1') -CargoHome $cargoCache -Output (Join-Path $env:CARGO_TARGET_DIR 'release') | Out-Null
    Write-Output (Join-Path $env:CARGO_TARGET_DIR 'release\volna.exe')
} finally { Pop-Location }
