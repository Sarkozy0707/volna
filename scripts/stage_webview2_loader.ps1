param(
    [Parameter(Mandatory=$true)][string]$CargoHome,
    [Parameter(Mandatory=$true)][string]$Output
)
$ErrorActionPreference = 'Stop'
# This is the x64 loader from the pinned SDK carried by webview2-com-sys.
# No download, installation, PATH persistence, or Runtime provisioning.
$expected = '86545b66cdb0603bc26b626fb9ad610cb6e71f28d468f5ea66df23b03dda96d5'
$sources = @(Get-ChildItem -LiteralPath (Join-Path $CargoHome 'registry\src') -Directory | ForEach-Object {
    $candidate = Join-Path $_.FullName 'webview2-com-sys-0.39.1\x64\WebView2Loader.dll'
    if (Test-Path -LiteralPath $candidate -PathType Leaf) { $candidate }
})
if ($sources.Count -ne 1) { throw 'Expected exactly one pinned WebView2 source in Cargo cache.' }
$source = $sources[0]
if ((Get-FileHash -LiteralPath $source -Algorithm SHA256).Hash.ToLowerInvariant() -ne $expected) { throw 'Pinned WebView2 loader checksum mismatch.' }
$signature = Get-AuthenticodeSignature -LiteralPath $source
if ($signature.Status -ne 'Valid' -or $signature.SignerCertificate.Subject -notmatch 'O=Microsoft Corporation') { throw 'Expected valid Microsoft loader signature.' }
$out = [IO.Path]::GetFullPath($Output)
if (-not (Test-Path -LiteralPath $out)) { New-Item -ItemType Directory -Path $out | Out-Null }
$destination = Join-Path $out 'WebView2Loader.dll'
if (Test-Path -LiteralPath $destination) {
    if ((Get-FileHash -LiteralPath $destination -Algorithm SHA256).Hash.ToLowerInvariant() -ne $expected) { throw 'Refusing to overwrite an unexpected loader.' }
} else { Copy-Item -LiteralPath $source -Destination $destination }
Write-Output $destination
