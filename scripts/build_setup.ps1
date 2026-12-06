param([Parameter(Mandatory=$true)][string]$PayloadSource, [string]$Cargo = 'cargo')
$ErrorActionPreference = 'Stop'
$resolved = (Resolve-Path -LiteralPath $PayloadSource).Path
$oldPayload = $env:VOLNA_SETUP_PAYLOAD_RS
$projectRoot = Split-Path -Parent $PSScriptRoot
Push-Location -LiteralPath $projectRoot
try {
    $env:VOLNA_SETUP_PAYLOAD_RS = $resolved
    & $Cargo build --release --locked --offline --features installer --bin volna-setup
    if ($LASTEXITCODE -ne 0) { throw 'Setup build failed' }
} finally {
    $env:VOLNA_SETUP_PAYLOAD_RS = $oldPayload
    Pop-Location
}
