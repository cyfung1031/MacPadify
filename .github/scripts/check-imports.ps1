# Fails when an executable imports the C runtime from a DLL. macpadify.exe is a single portable
# file: on a clean Windows install there is no Visual C++ Redistributable to load it from.
# .cargo/config.toml links it statically (+crt-static); this checks the result, per target.
param([Parameter(Mandatory)][string]$Exe)
$ErrorActionPreference = 'Stop'

$vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
$dumpbin = & $vswhere -latest -products * -find 'VC\Tools\MSVC\*\bin\Hostx64\x64\dumpbin.exe' |
    Select-Object -Last 1
if (-not $dumpbin) { throw 'dumpbin.exe was not found' }

$output = & $dumpbin /nologo /dependents $Exe
if ($LASTEXITCODE -ne 0) { throw "dumpbin failed on $Exe" }
$dlls = @($output | ForEach-Object { $_.Trim() } | Where-Object { $_ -match '^[\w.-]+\.dll$' })
if ($dlls.Count -eq 0) { throw "no imports were found in ${Exe}: the check did not work" }
$crt = @($dlls | Where-Object { $_ -match '^(vcruntime|msvcp|msvcr|ucrtbase|concrt|api-ms-win-crt-)' })

if ($env:GITHUB_STEP_SUMMARY) {
    "- Imports of ``$Exe``: $($dlls -join ', ')" | Out-File -Append $env:GITHUB_STEP_SUMMARY
}
Write-Host "$Exe imports: $($dlls -join ', ')"
if ($crt.Count -gt 0) {
    Write-Host "::error::$Exe needs the Visual C++ runtime: $($crt -join ', ')"
    exit 1
}
