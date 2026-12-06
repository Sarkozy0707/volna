param(
    [Parameter(Mandatory=$true)][string]$Executable,
    [Parameter(Mandatory=$true)][string]$Licenses,
    [Parameter(Mandatory=$true)][string]$Output,
    [string]$Python = 'python',
    [string]$Objdump = 'D:\SocialLeadRustBuild\mingw\mingw64\bin\objdump.exe',
    [string]$Setup = ''
)
$ErrorActionPreference = 'Stop'
$script = Join-Path $PSScriptRoot 'package_windows.py'
if ($Setup) { & $Python $script --out $Output --objdump $Objdump --setup $Setup }
else { & $Python $script --exe $Executable --licenses $Licenses --out $Output --objdump $Objdump }
if ($LASTEXITCODE -ne 0) { throw 'Packaging failed; do not publish partial output.' }
