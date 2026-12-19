# Real-package deployment control on clean, disposable GitHub-hosted Windows runners.
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
if ($env:RUNNER_ENVIRONMENT -ne 'github-hosted' -or $env:GITHUB_REPOSITORY -ne 'ousir0/osir-client' -or $env:RUNNER_OS -ne 'Windows' -or !$env:RUNNER_TEMP) { throw 'Disposable runner required' }
if ($PSVersionTable.PSVersion.Major -ne 5) { throw 'Match Windows PowerShell used by the product' }

$identity = 'OpenAI.Codex'
$family = 'OpenAI.Codex_2p2nqsd0c76g0'
$publisher = 'CN=50BDFD77-8903-4850-9FFE-6E8522F64D5B'
$channels = @('Microsoft-Windows-AppXDeploymentServer/Operational','Microsoft-Windows-AppxPackaging/Operational')
$oldVersion = [version]'26.1212.4238.0'
$oldHash = '44aa7d35e7a6928e7f3a3a759a69848625e2742db0e32cb11a4a6eeb1bf2c317'
$oldUrl = "https://osirvedio.cn-nb1.rains3.com/osir-client/tool-mirrors/codex/$oldHash/ChatGPT-x64.msix"
$officialUrl = 'https://persistent.oaistatic.com/codex-app-prod/ChatGPT-x64.msix'
$dist = Join-Path $env:RUNNER_TEMP 'osir-appx-lock-packages'
$out = Join-Path $env:RUNNER_TEMP 'osir-appx-lock-evidence'
New-Item -ItemType Directory -Path $dist,$out | Out-Null
$oldPath = Join-Path $dist 'old.msix'
$newPath = Join-Path $dist 'official.msix'
$receipt = Join-Path $out 'appx-contrast.jsonl'

function Record($row) {
    $row.time = (Get-Date).ToUniversalTime().ToString('o')
    $line = $row | ConvertTo-Json -Depth 8 -Compress
    Add-Content -LiteralPath $receipt -Value $line -Encoding UTF8
    Write-Host $line
}
function Get-Codex {
    $packages = @(Get-AppxPackage -Name $identity)
    if ($packages.Count -eq 0) { return $null }
    if ($packages.Count -ne 1 -or $packages[0].PackageFamilyName -cne $family -or $packages[0].Publisher -cne $publisher -or [string]$packages[0].SignatureKind -cne 'Store') { throw 'Unexpected registered package' }
    return $packages[0]
}
function Codes([string]$text) {
    return @([regex]::Matches($text, '(?i)0x[0-9a-f]{8}\b') | ForEach-Object { $_.Value.ToUpperInvariant() } | Sort-Object -Unique)
}
function ProcessNames([string]$text) {
    return @([regex]::Matches($text, '(?i)(?<![a-z0-9_.-])[a-z0-9_.-]{1,80}\.exe\b') | ForEach-Object { $_.Value.ToLowerInvariant() } | Sort-Object -Unique)
}
function PackageProcesses {
    $installed = Get-Codex
    if (!$installed) { return }
    $prefix = $installed.InstallLocation.TrimEnd('\') + '\'
    Get-CimInstance Win32_Process |
        Where-Object { $_.ExecutablePath -and $_.ExecutablePath.StartsWith($prefix,[StringComparison]::OrdinalIgnoreCase) } |
        ForEach-Object { if ($_.Name -match '^[a-zA-Z0-9_.-]{1,80}\.exe$') { $_.Name.ToLowerInvariant() } } |
        Sort-Object -Unique
}
function RelatedEvents([datetime]$start, [string[]]$activity) {
    foreach ($channel in $channels) {
        $events = @(Get-WinEvent -FilterHashtable @{LogName=$channel; StartTime=$start} -ErrorAction SilentlyContinue)
        foreach ($event in $events | Sort-Object TimeCreated) {
            $message = [string]$event.Message
            $eventActivity = ([string]$event.ActivityId).ToLowerInvariant()
            if ($message -notmatch 'OpenAI\.Codex|osir-appx-lock-packages' -and (!$eventActivity -or $eventActivity -notin $activity)) { continue }
            Record ([ordered]@{type='event';channel=$channel;id=$event.Id;level=$event.Level;activity=$eventActivity;eventTime=$event.TimeCreated.ToUniversalTime().ToString('o');codes=@(Codes $message);processNames=@(ProcessNames $message)})
        }
    }
}
function Deploy([string]$phase, [string]$mode, [scriptblock]$command) {
    $start = Get-Date
    $before = @(PackageProcesses)
    $activity = @()
    $row = [ordered]@{type='deployment';phase=$phase;mode=$mode;success=$false;errorCodes=@();exceptionHresult=$null;beforeProcessNames=$before}
    try {
        & $command
        $row.success = $true
    } catch {
        $message = [string]$_.Exception.Message
        $row.exceptionHresult = '0x{0:X8}' -f $_.Exception.HResult
        $row.errorCodes = @(Codes ($message + ' ' + [string]$_.FullyQualifiedErrorId))
        $row.reportedProcessNames = @(ProcessNames $message)
        $activity = @([regex]::Matches($message, '(?i)\b[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}\b') | ForEach-Object { $_.Value.ToLowerInvariant() } | Sort-Object -Unique)
    }
    $row.activity = $activity
    $row.afterProcessNames = @(PackageProcesses)
    $current = Get-Codex
    $row.registeredVersion = if ($current) { [string]$current.Version } else { $null }
    Record $row
    RelatedEvents $start $activity
    return $row
}
function Download([string]$url, [string]$path, [long]$expected) {
    & curl.exe --proto '=https' --max-time 540 --retry 1 --max-filesize $expected -fsS -o $path $url
    if ($LASTEXITCODE -ne 0 -or (Get-Item -LiteralPath $path).Length -ne $expected) { throw 'Package transfer or size validation failed' }
}
function Validate([string]$path, [version]$version, [string]$sha) {
    $actual = (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($sha -and $actual -cne $sha) { throw 'Package digest does not match pinned release' }
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $zip = [IO.Compression.ZipFile]::OpenRead($path)
    try {
        $entry = $zip.GetEntry('AppxManifest.xml')
        if (!$entry -or $entry.Length -gt 1048576) { throw 'Invalid MSIX manifest' }
        $reader = [IO.StreamReader]::new($entry.Open())
        try { [xml]$xml = $reader.ReadToEnd() } finally { $reader.Dispose() }
    } finally { $zip.Dispose() }
    $id = $xml.Package.Identity
    if ($id.Name -cne $identity -or $id.Publisher -cne $publisher -or $id.ProcessorArchitecture -cne 'x64' -or [version]$id.Version -ne $version) { throw 'MSIX manifest does not match release' }
    $signature = Get-AuthenticodeSignature -LiteralPath $path
    if ($signature.Status -ne 'Valid' -or $signature.SignerCertificate.Subject -cne $publisher -or $signature.SignerCertificate.Issuer -notmatch '(^|,\s*)CN=Microsoft Marketplace CA' -or $signature.SignerCertificate.Issuer -notmatch '(^|,\s*)O=Microsoft Corporation(,|$)') { throw 'Marketplace signature validation failed' }
    Record ([ordered]@{type='package';version=[string]$version;sha256=$actual;bytes=(Get-Item -LiteralPath $path).Length;marketplaceSignature='Valid'})
}
function Open-ReadOnlyHandle([string]$path) {
    [IO.File]::Open($path,[IO.FileMode]::Open,[IO.FileAccess]::Read,[IO.FileShare]::Read)
}
function Record-MissingAttempt([string]$phase) {
    Record ([ordered]@{type='comparison';phase=$phase;reason='registered upgrade already verified'})
}

if (Get-Codex) { throw 'Codex already registered on the runner' }
Record ([ordered]@{type='environment';runner=$env:ImageOS;imageVersion=$env:ImageVersion;windowsBuild=[Environment]::OSVersion.Version.ToString();powershell=$PSVersionTable.PSVersion.ToString()})
$head = Invoke-WebRequest -Uri $officialUrl -Method Head -MaximumRedirection 0 -UseBasicParsing
$newVersion = [version]$head.Headers['x-ms-meta-package_version']
$newSize = [long]$head.Headers['Content-Length']
if ($head.StatusCode -ne 200 -or $head.Headers['x-ms-meta-package_identity'] -cne $identity -or $head.Headers['x-ms-meta-architecture'] -cne 'x64' -or $newVersion -le $oldVersion -or $newSize -lt 1000000 -or $newSize -gt 1500000000) { throw 'Official MSIX metadata did not identify a newer bounded x64 package' }
Download $oldUrl $oldPath 776539121
Download $officialUrl $newPath $newSize
Validate $oldPath $oldVersion $oldHash
Validate $newPath $newVersion ''
[IO.File]::SetAttributes($oldPath,[IO.FileAttributes]::Temporary)
[IO.File]::SetAttributes($newPath,[IO.FileAttributes]::Temporary)
$lock = Open-ReadOnlyHandle $oldPath
try {
    $initial = Deploy 'initial' 'read-handle' { Add-AppxPackage -Path $oldPath -ErrorAction Stop }
} finally { $lock.Dispose() }
if (!$initial.success -or $initial.registeredVersion -ne [string]$oldVersion) { throw 'Old MSIX deployment failed' }
$manifest = Join-Path (Get-Codex).InstallLocation 'AppxManifest.xml'
$repair = Deploy 'same-version-register' 'registered-manifest' { Add-AppxPackage -Register $manifest -DisableDevelopmentMode -ErrorAction Stop }
if (!$repair.success -or $repair.registeredVersion -ne [string]$oldVersion) { throw 'Registration repair failed' }
$upgrade = { Add-AppxPackage -Path $newPath -ErrorAction Stop }
$lock = Open-ReadOnlyHandle $newPath
try {
    $first = Deploy 'upgrade-immediate' 'read-handle' $upgrade
    if ($first.registeredVersion -ne [string]$newVersion) {
        Start-Sleep -Seconds 30
        $same = Deploy 'upgrade-after-30s' 'same-command-same-handle' $upgrade
    } else { Record-MissingAttempt 'upgrade-after-30s'; $same = $first }
} finally { $lock.Dispose() }
if ($same.registeredVersion -ne [string]$newVersion) {
    $released = Deploy 'upgrade-after-release' 'same-command-no-handle' $upgrade
    if ($released.registeredVersion -ne [string]$newVersion) {
        Start-Sleep -Seconds 30
        $released = Deploy 'upgrade-after-release-30s' 'same-command-no-handle' $upgrade
    }
} else { Record-MissingAttempt 'upgrade-after-release'; $released = $same }
Record ([ordered]@{type='summary';oldVersion=[string]$oldVersion;officialVersion=[string]$newVersion;registeredVersion=$released.registeredVersion;upgradeConfirmed=($released.registeredVersion -eq [string]$newVersion)})
