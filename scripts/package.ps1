param(
    [Parameter(Mandatory=$true)][string]$Executable,
    [Parameter(Mandatory=$true)][string]$Licenses,
    [Parameter(Mandatory=$true)][string]$Output,
    [string]$Python = 'python',
    [string]$Objdump = 'D:\SocialLeadRustBuild\mingw\mingw64\bin\objdump.exe',
    [string]$Setup = '',
    [string]$WebView2Loader = ''
)
$ErrorActionPreference = 'Stop'
$script = Join-Path $PSScriptRoot 'package_windows.py'
if ($Setup) { & $Python $script --out $Output --objdump $Objdump --setup $Setup }
else { & $Python $script --exe $Executable --webview2-loader $WebView2Loader --licenses $Licenses --out $Output --objdump $Objdump }
if ($LASTEXITCODE -ne 0) { throw 'Packaging failed; do not publish partial output.' }
