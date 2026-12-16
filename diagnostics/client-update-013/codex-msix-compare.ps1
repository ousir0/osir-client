# Independent comparison of verification modes on a disposable GitHub Windows host.
$ErrorActionPreference='Stop'
$ProgressPreference='SilentlyContinue'
if ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_OS -ne 'Windows' -or !$env:RUNNER_TEMP -or $env:GITHUB_REPOSITORY -ne 'ousir0/osir-client') { throw 'Isolated runner only' }
if (@(Get-AppxPackage -Name OpenAI.Codex).Count -ne 0) { throw 'Unclean fixture' }
$expected = '44aa7d35e7a6928e7f3a3a759a69848625e2742db0e32cb11a4a6eeb1bf2c317'
$dest = Join-Path $env:RUNNER_TEMP ('osir-codex-' + [guid]::NewGuid().ToString('N') + '.msix')
$urls = @('https://persistent.oaistatic.com/codex-app-prod/ChatGPT-x64.msix', "https://osirvedio.cn-nb1.rains3.com/osir-client/tool-mirrors/codex/$expected/ChatGPT-x64.msix")
$out = Join-Path $env:RUNNER_TEMP 'osir-update-evidence'
New-Item -ItemType Directory -Path $out | Out-Null
$verified = $false
foreach ($url in $urls) {
  curl.exe --proto '=https' --max-filesize 776539121 --max-time 900 --retry 1 -fsS -o $dest $url
  if ($LASTEXITCODE -eq 0 -and (Get-Item $dest).Length -eq 776539121 -and (Get-FileHash $dest).Hash -eq $expected) {
    $verified=$true
    break
  }
}
if (!$verified) { throw 'No matching release' }
[IO.File]::SetAttributes($dest, [IO.FileAttributes]::Temporary)
$results=@()
$publisher='CN=50BDFD77-8903-4850-9FFE-6E8522F64D5B'
function Test-Registration {
  $entries = @(Get-AppxPackage -Name OpenAI.Codex)
  if ($entries.Count -eq 0) { return $false }
  if ($entries.Count -ne 1 -or $entries[0].Publisher -cne $publisher -or [string]$entries[0].Version -ne '26.1212.4238.0' -or $entries[0].PackageFamilyName -cne 'OpenAI.Codex_2p2nqsd0c76g0') { throw 'Unexpected registration' }
  return $true
}
$securityModule = Join-Path $env:WINDIR 'System32\WindowsPowerShell\v1.0\Modules\Microsoft.PowerShell.Security\Microsoft.PowerShell.Security.psd1'
Write-Host 'Windows PowerShell' $PSVersionTable.PSVersion.ToString() 'Security manifest present:' (Test-Path -LiteralPath $securityModule)
foreach ($mode in @('shared-writer','single-reader','closed')) {
  $stream=$null
  $row=[ordered]@{mode=$mode;sha256=$expected;verified=$false;registered=$false;stage='open'}
  try {
    if ($mode -eq 'shared-writer') { $stream=[IO.File]::Open($dest,'Open','ReadWrite',[IO.FileShare]7) }
    if ($mode -eq 'single-reader') { $stream=[IO.File]::Open($dest,'Open','Read','Read') }
    $row.stage='import'
    Import-Module $securityModule -ErrorAction Stop
    $row.stage='signature'
    $sig = Get-AuthenticodeSignature -LiteralPath $dest
    $row.sigStatus=[string]$sig.Status
    if ($sig.Status -ne 'Valid' -or $sig.SignerCertificate.Subject -cne $publisher -or $sig.SignerCertificate.Issuer -notmatch '(^|,\s*)CN=Microsoft Marketplace CA' -or $sig.SignerCertificate.Issuer -notmatch '(^|,\s*)O=Microsoft Corporation(,|$)') { throw 'Marketplace signature required' }
    $row.verified=$true
    $row.stage='deploy'
    if (!(Test-Registration)) {
      $row.attempted=$true
      Add-AppxPackage -Path $dest -ErrorAction Stop
    }
    $row.registered=Test-Registration
    $row.stage='complete'
  } catch {
    $row.type=$_.Exception.GetType().FullName
    $row.errorCode=('{0:X8}' -f $_.Exception.HResult)
    $row.id=([string]$_.FullyQualifiedErrorId).Split(',')[0]
    $row.codes=@([regex]::Matches($_.Exception.Message,'0x[0-9a-fA-F]{8}') | ForEach-Object Value)
    $row.cause=([string]$_.Exception.Message).Replace($dest,'[package]').Split([char]10)[0].Substring(0,[Math]::Min(220,([string]$_.Exception.Message).Replace($dest,'[package]').Split([char]10)[0].Length))
  } finally {
    if ($stream) { $stream.Dispose() }
  }
  Write-Host ('COMPARE ' + ($row | ConvertTo-Json -Compress))
  $results += $row
}
$results | ConvertTo-Json -Depth 6 | Set-Content (Join-Path $out 'comparison.json') -Encoding utf8
if (!(Test-Registration)) { throw 'Windows did not register the package in any mode' }
