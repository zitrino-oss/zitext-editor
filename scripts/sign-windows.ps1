# Sign Windows installers in place and verify the signatures.
#
# Usage: sign-windows.ps1 <file>...
# Reads WINDOWS_CERTIFICATE (base64 .pfx) and WINDOWS_CERTIFICATE_PASSWORD.
#
# Made for a disposable CI machine: it makes this machine trust the certificate.

param(
  [Parameter(ValueFromRemainingArguments)]
  [string[]]$Path
)

$ErrorActionPreference = 'Stop'

if (-not $env:WINDOWS_CERTIFICATE -or -not $env:WINDOWS_CERTIFICATE_PASSWORD) {
  throw "WINDOWS_CERTIFICATE and WINDOWS_CERTIFICATE_PASSWORD must be set"
}
if (-not $Path) { throw "Usage: sign-windows.ps1 <file>..." }
$files = @($Path | ForEach-Object { (Get-Item -LiteralPath $_).FullName })

$signtool = Get-ChildItem -Path "C:\Program Files (x86)\Windows Kits\10\bin" -Filter "signtool.exe" -Recurse |
  Where-Object { $_.FullName -like "*x64*" } |
  Select-Object -Last 1
if (-not $signtool) { throw "signtool was not found" }

$pfx = Join-Path ([IO.Path]::GetTempPath()) "$([Guid]::NewGuid()).pfx"
try {
  [IO.File]::WriteAllBytes($pfx, [Convert]::FromBase64String($env:WINDOWS_CERTIFICATE))
  $password = ConvertTo-SecureString $env:WINDOWS_CERTIFICATE_PASSWORD -AsPlainText -Force
  Import-PfxCertificate -FilePath $pfx -CertStoreLocation Cert:\CurrentUser\My -Password $password | Out-Null

  # The current signing certificate is self-signed, so its chain does not
  # terminate in a publicly trusted root. `signtool verify /pa` below would
  # therefore reject it. Trust the end-entity certificate on THIS runner only
  # (LocalMachine Root + TrustedPublisher) so verification passes in-pipeline.
  # NOTE: this grants no trust on end-user machines: installers remain
  # self-signed and users will still see an "Unknown Publisher" prompt.
  $pfxData = Get-PfxData -FilePath $pfx -Password $password
  $publicCert = $pfxData.EndEntityCertificates[0]
  foreach ($storeName in @('Root', 'TrustedPublisher')) {
    $store = New-Object System.Security.Cryptography.X509Certificates.X509Store($storeName, 'LocalMachine')
    $store.Open('ReadWrite'); $store.Add($publicCert); $store.Close()
  }

  foreach ($file in $files) {
    & $signtool.FullName sign /f $pfx /p $env:WINDOWS_CERTIFICATE_PASSWORD /tr http://timestamp.digicert.com /td sha256 /fd sha256 $file
    if ($LASTEXITCODE -ne 0) { throw "signtool could not sign $file (exit code $LASTEXITCODE)" }
    & $signtool.FullName verify /pa /all $file
    if ($LASTEXITCODE -ne 0) { throw "The signature of $file is not valid (exit code $LASTEXITCODE)" }
  }
} finally {
  Remove-Item -LiteralPath $pfx -Force -ErrorAction SilentlyContinue
}
