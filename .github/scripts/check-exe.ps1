# Fails when macpadify.exe is over its size budget (docs/ARCHITECTURE.md §11), or lacks the manifest,
# the icon or the version information that crates/macpadify/build.rs embeds.
param([Parameter(Mandatory)][string]$Exe, [double]$MaxMB = 20)
$ErrorActionPreference = 'Stop'
$file = Get-Item $Exe

$mb = [math]::Round($file.Length / 1MB, 2)
Write-Host "${Exe}: $mb MB (budget $MaxMB MB)"
if ($env:GITHUB_STEP_SUMMARY) {
    "- Size of ``$Exe``: $mb MB (budget $MaxMB MB)" | Out-File -Append $env:GITHUB_STEP_SUMMARY
}
if ($mb -gt $MaxMB) { throw "$Exe is over the size budget" }

$info = $file.VersionInfo
$version = (Select-String -Path (Join-Path $PSScriptRoot '../../Cargo.toml') -Pattern '^version = "(.+)"').Matches[0].Groups[1].Value
if ($info.ProductName -ne 'MacPadify' -or $info.FileVersion -ne $version) {
    throw "version information: '$($info.ProductName)' '$($info.FileVersion)', expected 'MacPadify' '$version'"
}

Add-Type -Namespace Native -Name Icons -MemberDefinition @'
[DllImport("shell32.dll", CharSet = CharSet.Unicode)]
public static extern uint ExtractIconExW(string file, int index, IntPtr[] large, IntPtr[] small, uint count);
'@
$icons = [Native.Icons]::ExtractIconExW($file.FullName, -1, $null, $null, 0)
if ($icons -ne 1) { throw "$icons icons, expected 1" }

$text = [Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes($file.FullName))
if (-not $text.Contains('requestedExecutionLevel')) { throw 'no application manifest' }
Write-Host "icon, version $version and manifest are there"
