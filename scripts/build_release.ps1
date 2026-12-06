param(
    [Parameter(Mandatory=$true)][string]$Python,
    [Parameter(Mandatory=$true)][string]$CargoHome,
    [Parameter(Mandatory=$true)][string]$RustRoot,
    [Parameter(Mandatory=$true)][string]$MingwBin,
    [Parameter(Mandatory=$true)][string]$Output,
    [switch]$SkipTests
)
$ErrorActionPreference = 'Stop'
$projectRoot = Split-Path -Parent $PSScriptRoot
$cargo = Join-Path $RustRoot 'bin\cargo.exe'
$objdump = Join-Path $MingwBin 'objdump.exe'
$windres = Join-Path $MingwBin 'windres.exe'
foreach ($tool in @($Python,$cargo,$objdump,$windres)) { if (-not (Test-Path -LiteralPath $tool -PathType Leaf)) { throw "Trusted tool missing: $tool" } }
if (Test-Path -LiteralPath $Output) { throw 'Use a fresh output directory; release scripts never recursively overwrite it.' }
$out = [IO.Path]::GetFullPath($Output)
if ($out -match '[^\x00-\x7f]') { throw 'ASCII build/output directory required by GNU tools.' }
New-Item -ItemType Directory -Path $out | Out-Null
$saved = @{}
foreach ($key in @('PATH','CARGO_HOME','CARGO_TARGET_DIR','VOLNA_WINDRES','VOLNA_SETUP_PAYLOAD_RS','PYTHONIOENCODING')) { $saved[$key] = [Environment]::GetEnvironmentVariable($key,'Process') }
Push-Location -LiteralPath $projectRoot
try {
    $env:PATH = (Join-Path $RustRoot 'bin') + ';' + $MingwBin + ';' + $env:PATH
    $env:CARGO_HOME = [IO.Path]::GetFullPath($CargoHome)
    if (-not $env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR = Join-Path $out 'target' }
    $env:VOLNA_WINDRES = $windres
    $env:VOLNA_SETUP_PAYLOAD_RS = $null
    $env:PYTHONIOENCODING = 'utf-8'
    $loader = & (Join-Path $PSScriptRoot 'stage_webview2_loader.ps1') -CargoHome $CargoHome -Output (Join-Path $env:CARGO_TARGET_DIR 'release')
    $env:PATH = (Join-Path $env:CARGO_TARGET_DIR 'release') + ';' + $env:PATH
    if (-not $SkipTests) {
        & $cargo test --release --locked --offline --bin volna --lib --tests
        if ($LASTEXITCODE -ne 0) { throw 'Application tests failed' }
        & $cargo test --release --locked --offline --features installer --bin volna-setup
        if ($LASTEXITCODE -ne 0) { throw 'Installer unit tests failed' }
    }
    & $cargo build --release --locked --offline --bin volna
    if ($LASTEXITCODE -ne 0) { throw 'Application build failed' }
    $tree = & $cargo tree --locked --offline --target x86_64-pc-windows-gnu --features installer --edges 'normal,build' --prefix none --format '{p}'
    if ($LASTEXITCODE -ne 0) { throw 'Target dependency tree failed' }
    $treePath = Join-Path $out 'cargo-tree.txt'
    [IO.File]::WriteAllLines($treePath, [string[]]$tree, [Text.UTF8Encoding]::new($false))
    $licenses = Join-Path $out 'licenses'
    & $Python (Join-Path $PSScriptRoot 'collect_licenses.py') --tree $treePath --cargo-home $CargoHome --rust-root $RustRoot --output $licenses
    if ($LASTEXITCODE -ne 0) { throw 'License completeness/checksum gate failed' }
    $package = Join-Path $out 'package'
    & $Python (Join-Path $PSScriptRoot 'package_windows.py') --exe (Join-Path $env:CARGO_TARGET_DIR 'release\volna.exe') --webview2-loader $loader --licenses $licenses --out $package --objdump $objdump
    if ($LASTEXITCODE -ne 0) { throw 'Portable/payload preparation failed' }
    $env:VOLNA_SETUP_PAYLOAD_RS = Join-Path $package 'setup_payload.rs'
    & $cargo build --release --locked --offline --features installer --bin volna-setup
    if ($LASTEXITCODE -ne 0) { throw 'Setup build failed' }
    & $Python (Join-Path $PSScriptRoot 'package_windows.py') --out $package --objdump $objdump --setup (Join-Path $env:CARGO_TARGET_DIR 'release\volna-setup.exe')
    if ($LASTEXITCODE -ne 0) { throw 'Final setup dependency/integrity gate failed' }
    Write-Output "Release artifacts: $package"
} finally {
    foreach ($key in $saved.Keys) { [Environment]::SetEnvironmentVariable($key,$saved[$key],'Process') }
    Pop-Location
}
