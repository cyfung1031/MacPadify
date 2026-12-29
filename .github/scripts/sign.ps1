# Signs an executable when a code-signing certificate is configured, and does nothing otherwise.
# Repository secrets: WINDOWS_CERTIFICATE (a .pfx file, base64) and WINDOWS_CERTIFICATE_PASSWORD.
# -Test signs with a throwaway certificate instead, so CI notices when this script breaks.
param([Parameter(Mandatory)][string]$Exe, [switch]$Test)
$ErrorActionPreference = 'Stop'

if (-not $Test -and -not $env:WINDOWS_CERTIFICATE) {
    Write-Host "::notice::no code-signing certificate is configured: $Exe stays unsigned"
    exit 0
}
$signtool = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\signtool.exe" |
    Sort-Object { [version]$_.Directory.Parent.Name } | Select-Object -Last 1
if (-not $signtool) { throw 'signtool.exe was not found' }

$pfx = Join-Path ([IO.Path]::GetTempPath()) "$([guid]::NewGuid()).pfx"
try {
    if ($Test) {
        $password = [guid]::NewGuid().ToString()
        $cert = New-SelfSignedCertificate -Type CodeSigningCert -Subject 'CN=MacPadify CI test' `
            -CertStoreLocation Cert:\CurrentUser\My
        $secure = ConvertTo-SecureString $password -AsPlainText -Force
        Export-PfxCertificate -Cert $cert -FilePath $pfx -Password $secure | Out-Null
        Remove-Item $cert.PSPath
        $timestamp = @()
    } else {
        $password = $env:WINDOWS_CERTIFICATE_PASSWORD
        [IO.File]::WriteAllBytes($pfx, [Convert]::FromBase64String($env:WINDOWS_CERTIFICATE))
        # With a timestamp the signature outlives the certificate.
        $timestamp = '/tr', 'http://timestamp.digicert.com', '/td', 'sha256'
    }
    & $signtool.FullName sign /q /fd sha256 /f $pfx /p $password /d MacPadify @timestamp $Exe
    if ($LASTEXITCODE -ne 0) { throw "signing $Exe failed" }
} finally {
    Remove-Item $pfx -ErrorAction SilentlyContinue
}

$signature = Get-AuthenticodeSignature $Exe
Write-Host "$Exe is signed by $($signature.SignerCertificate.Subject): $($signature.Status)"
if (-not $signature.SignerCertificate) { throw 'there is no signature' }
if (-not $Test -and $signature.Status -ne 'Valid') { throw 'Windows does not trust the signature' }
