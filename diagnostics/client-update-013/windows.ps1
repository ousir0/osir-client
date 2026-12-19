param(
    [Parameter(Mandatory)][ValidateSet('ordinary','schema31','fresh','old-node','healthy-node','codex')][string]$Scenario,
    [Parameter(Mandatory)][string]$Candidate,
    [Parameter(Mandatory)][string]$Schema,
    [Parameter(Mandatory)][string]$OriginalRun,
    [switch]$BaselinePreflight
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$usePublicFeed = $env:OSIR_PUBLIC_FEED -eq 'true'
if ($usePublicFeed -and ($BaselinePreflight -or $Scenario -notin @('ordinary','schema31'))) { throw 'Public update verification requires a production baseline' }
if (-not $IsWindows -or $env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted' -or $env:RUNNER_OS -ne 'Windows' -or -not $env:RUNNER_TEMP) {
    throw 'A disposable GitHub-hosted Windows runner is required'
}
$root = Join-Path $env:RUNNER_TEMP ('osir-real-update-' + [guid]::NewGuid().ToString('N'))
$out = Join-Path $env:RUNNER_TEMP 'osir-update-evidence'
$install = Join-Path $root '应用目录'
$profilePath = [Environment]::GetFolderPath('UserProfile')
if (-not $profilePath -or -not $env:USERPROFILE -or
    [IO.Path]::GetFullPath($profilePath) -ne [IO.Path]::GetFullPath($env:USERPROFILE) -or
    ((Get-Item -LiteralPath $profilePath -Force).Attributes -band [IO.FileAttributes]::ReparsePoint)) {
    throw 'The disposable runner must have a verified Windows user profile'
}
if ($Scenario -in @('ordinary', 'schema31')) {
    foreach ($directory in @('.osir_client', '.cc-switch', '.codex', '.claude')) {
        if (Get-Item -LiteralPath (Join-Path $profilePath $directory) -Force -ErrorAction SilentlyContinue) {
            throw 'Refusing to put upgrade fixtures in a profile with existing tool data'
        }
    }
    if ($env:CC_SWITCH_TEST_HOME) { throw 'The updater child must use the same default runner profile' }
}
$dbDir = Join-Path $profilePath '.osir_client'
$db = Join-Path $dbDir 'osir_client.db'
$exe = Join-Path $install 'osir_client.exe'
$schemaFile = (Resolve-Path $Schema).Path
if ((Test-Path $dbDir) -or (Get-Process osir_client -ErrorAction SilentlyContinue)) {
    throw 'Refusing to reuse application data or an existing desktop process'
}
if ($BaselinePreflight -and $Scenario -notin @('ordinary', 'schema31')) {
    throw 'The baseline preflight only supports update scenarios'
}
if (-not $BaselinePreflight -and ($env:INSTALLER_SHA256 -cnotmatch '^[0-9a-f]{64}$' -or $env:EXECUTABLE_SHA256 -cnotmatch '^[0-9a-f]{64}$')) {
    throw 'Finalized artifact checksums are required'
}
$setup = $null
if (-not $BaselinePreflight) {
    $manifestPath = Join-Path $Candidate 'build-manifest.json'
    $manifest = Get-Content -LiteralPath $manifestPath -Raw | ConvertFrom-Json
    if ($manifest.version -ne '0.1.18' -or $manifest.channel -ne 'prod' -or
        $manifest.target -ne 'x86_64-pc-windows-msvc' -or
        $manifest.sourceProvenance.sourceSha256 -ne $env:OSIR_SOURCE_SHA256 -or
        $manifest.sourceProvenance.git.head -ne $env:OSIR_SOURCE_HEAD -or
        $manifest.sourceProvenance.verifiedAtEnd -ne $true -or
        $manifest.installerArtifact.sha256 -ne $env:INSTALLER_SHA256 -or
        $manifest.mainExecutableArtifact.sha256 -ne $env:EXECUTABLE_SHA256 -or
        $manifest.installerArtifact.name -ne 'OSIR-Client-prod-0.1.18-x86_64-pc-windows-msvc-setup.exe') {
        throw 'Candidate manifest does not match local finalization'
    }
    $setup = (Resolve-Path (Join-Path $Candidate $manifest.installerArtifact.name)).Path
}
function Assert-Hash([string]$Path, [string]$Expected) {
    if ((Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant() -cne $Expected) {
        throw 'Artifact SHA-256 mismatch'
    }
}
if ($setup) { Assert-Hash $setup $env:INSTALLER_SHA256 }
New-Item -ItemType Directory $root,$out | Out-Null

function Install-App([string]$Installer) {
    Write-Host "Installing $([IO.Path]::GetFileName($Installer))"
    $process = Start-Process -FilePath $Installer -ArgumentList ('/S /D=' + $install) -PassThru
    if (-not $process.WaitForExit(180000)) {
        Stop-Process -Id $process.Id -ErrorAction SilentlyContinue
        throw 'NSIS installer did not exit in three minutes'
    }
    if ($process.ExitCode -ne 0 -or -not (Test-Path $exe)) {
        throw "NSIS install failed with exit code $($process.ExitCode)"
    }
}
function Check-Window([string]$Mode, [string]$Version) {
    Write-Host "Checking the $Mode screen on $Version"
    $driver = if (Test-Path Variable:nodeDriver) { $nodeDriver } else { 'node' }
    & $driver (Join-Path $PSScriptRoot 'check-window.mjs') $port $Mode $out $Version
    if ($LASTEXITCODE -ne 0) { throw "Shipped renderer check failed in $Mode" }
}
function Check-Database([string]$Mode) {
    & python (Join-Path $PSScriptRoot 'database.py') $Mode $db $schemaFile $Scenario
    if ($LASTEXITCODE -ne 0) { throw "SQLite validation failed in $Mode" }
}
function Stop-App {
    Get-Process osir_client -ErrorAction SilentlyContinue |
        Where-Object { $_.Path -eq $exe } |
        ForEach-Object {
            Stop-Process -Id $_.Id
            if (-not $_.WaitForExit(15000)) { throw 'The owned desktop process did not exit' }
        }
}
function Invoke-Certutil([string]$Arguments) {
    $process = Start-Process -FilePath "$env:WINDIR/System32/certutil.exe" -ArgumentList $Arguments -PassThru -NoNewWindow
    if (-not $process.WaitForExit(20000)) {
        Stop-Process -Id $process.Id -Force -ErrorAction SilentlyContinue
        throw 'Windows certificate store command exceeded 20 seconds'
    }
    if ($process.ExitCode -ne 0) { throw "Windows certificate store command failed with exit code $($process.ExitCode)" }
}
function Start-TestFeed {
    Write-Host 'Starting the isolated updater feed'
    $openssl = @(
        (Join-Path $env:ProgramFiles 'Git/usr/bin/openssl.exe'),
        (Join-Path $env:ProgramFiles 'Git/mingw64/bin/openssl.exe')
    ) | Where-Object { Test-Path $_ -PathType Leaf } | Select-Object -First 1
    if (-not $openssl) { throw 'Git for Windows OpenSSL is required' }
    $rootCert = Join-Path $root 'ca.pem'
    $rootKey = Join-Path $root 'ca-key.pem'
    $serverKey = Join-Path $root 'server-key.pem'
    $serverRequest = Join-Path $root 'server.csr'
    $serverCert = Join-Path $root 'server.pem'
    $serverConfig = Join-Path $root 'server-extensions.cnf'
    "subjectAltName=DNS:osirclaw.com`nextendedKeyUsage=serverAuth`nkeyUsage=digitalSignature,keyEncipherment" |
        Set-Content -LiteralPath $serverConfig -Encoding ascii
    & $openssl req -x509 -newkey rsa:2048 -sha256 -nodes -days 2 -subj '/CN=OSIR 0.1.18 disposable test CA' -addext 'basicConstraints=critical,CA:TRUE' -addext 'keyUsage=critical,keyCertSign,cRLSign' -keyout $rootKey -out $rootCert
    if ($LASTEXITCODE -ne 0) { throw 'Could not generate runner CA' }
    & $openssl req -new -newkey rsa:2048 -nodes -subj '/CN=osirclaw.com' -keyout $serverKey -out $serverRequest
    if ($LASTEXITCODE -ne 0) { throw 'Could not generate runner server request' }
    & $openssl x509 -req -sha256 -days 2 -in $serverRequest -CA $rootCert -CAkey $rootKey -CAcreateserial -extfile $serverConfig -out $serverCert
    if ($LASTEXITCODE -ne 0) { throw 'Could not sign runner server certificate' }
    $der = Join-Path $root 'ca.cer'
    & $openssl x509 -in $rootCert -outform der -out $der
    if ($LASTEXITCODE -ne 0) { throw 'Could not export runner CA' }
    Write-Host 'Trusting the disposable feed CA in the runner machine store'
    $script:certificateThumbprint = (Get-FileHash -LiteralPath $der -Algorithm SHA1).Hash
    Invoke-Certutil ('-f -addstore Root "' + $der + '"')
    $script:certificateInstalled = $true
    Write-Host 'Routing the updater hostname to the disposable loopback feed'
    $script:hostsBytes = [IO.File]::ReadAllBytes($hostsPath)
    [IO.File]::AppendAllText($hostsPath, "`r`n127.0.0.1 osirclaw.com`r`n", [Text.Encoding]::ASCII)
    Clear-DnsClientCache
    Write-Host 'Launching the local HTTPS server'
    $log = Join-Path $out 'feed.log'
    $python = (Get-Command python.exe -CommandType Application -ErrorAction Stop | Select-Object -First 1).Source
    $script:feedProcess = Start-Process -FilePath $python -ArgumentList @(
        '-u', ('"' + (Join-Path $PSScriptRoot 'local-feed.py') + '"'),
        ('"' + $root + '"'), ('"' + $setup + '"')
    ) -PassThru -RedirectStandardError $log -RedirectStandardOutput (Join-Path $out 'feed-transfers.log')
    Write-Host "Checking HTTPS feed readiness for PID $($feedProcess.Id)"
    $lastFeedError = 'No matching response'
    for ($attempt=0; $attempt -lt 12; $attempt++) {
        if ($feedProcess.HasExited) { throw 'Loopback feed failed to start' }
        try {
            $feed = Invoke-RestMethod -Uri 'https://osirclaw.com/api/v1/osir-client/updater/prod.json' -NoProxy -TimeoutSec 5
            if ($feed.version -eq '0.1.18' -and $feed.platforms.'windows-x86_64'.signature -ceq $env:UPDATER_SIGNATURE) { return }
        } catch { $lastFeedError = $_.Exception.Message }
        Start-Sleep -Seconds 1
    }
    throw "Could not reach the isolated feed with normal HTTPS validation. $lastFeedError"
}
$listener = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback,0)
$listener.Start()
$port = $listener.LocalEndpoint.Port
$listener.Stop()
$key = [Microsoft.Win32.Registry]::LocalMachine.CreateSubKey('SOFTWARE\Policies\Microsoft\Edge\WebView2\AdditionalBrowserArguments')
$owned = @()
$hostsPath = Join-Path $env:WINDIR 'System32/drivers/etc/hosts'
$hostsBytes = $null
$certificateThumbprint = $null
$certificateInstalled = $false
$feedProcess = $null
try {
    foreach ($id in @('osir_client.exe', 'com.osir.client')) {
        if ($null -ne $key.GetValue($id)) { throw 'Existing WebView debugging policy' }
        $key.SetValue($id, "--remote-debugging-port=$port --remote-debugging-address=127.0.0.1 --lang=zh-CN")
        $owned += $id
    }
    if ($Scenario -eq 'codex') {
        Install-App $setup
        $next = Start-Process $exe -PassThru
        $oldPid = $null
    } elseif ($Scenario -in @('fresh','old-node','healthy-node')) {
        . (Join-Path $PSScriptRoot 'tools.ps1')
        Initialize-ToolEnvironment
        Install-App $setup
        $next = Start-Process $exe -PassThru
        $oldPid = $null
    } else {
        $baseline = Join-Path $root 'baseline.exe'
        $pins = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'baselines-018.json') -Raw | ConvertFrom-Json
        $pin = $pins.$Scenario
        $baselineVersion = $pin.version
        $baselineArtifact = $pin.artifacts.'windows-x86_64'
        $archive = "https://osirvedio.cn-nb1.rains3.com/osir-client/releases/$($pin.release)/$($baselineArtifact.name)"
        & curl.exe --fail --max-time 420 --speed-limit 1024 --speed-time 90 --output $baseline $archive
        if ($LASTEXITCODE -ne 0 -or (Get-Item $baseline).Length -ne $baselineArtifact.bytes) {
            throw 'Could not download exact production baseline'
        }
        Assert-Hash $baseline $baselineArtifact.sha256
        Install-App $baseline
        if ($Scenario -eq 'ordinary') {
            $baselineApp = Start-Process $exe -PassThru
            Check-Window prepare $baselineVersion
            Stop-App
        }
        Check-Database prepare
        if ($BaselinePreflight) {
            $setup = $baseline
            $env:OSIR_BASELINE_PREFLIGHT = '1'
            $env:UPDATER_SIGNATURE = 'YWNjZXB0YW5jZQ=='
        }
        if ($usePublicFeed) {
            $feed = Invoke-RestMethod -Uri 'https://osirclaw.com/api/v1/osir-client/updater/prod.json' -TimeoutSec 45
            $platform = $feed.platforms.'windows-x86_64'
            if ($feed.version -ne '0.1.18' -or $platform.signature -cne $env:UPDATER_SIGNATURE -or
                $platform.url -cne 'https://osirclaw.com/api/v1/osir-client/download/prod-0.1.18/windows-x86_64/updater') {
                throw 'Public production feed does not match candidate'
            }
        } else {
            Start-TestFeed
        }
        $old = Start-Process $exe -PassThru
        $oldPid = $old.Id
        if ($Scenario -eq 'schema31') { Check-Window recovery $baselineVersion }
        else { Check-Window update $baselineVersion }
        if ($BaselinePreflight) { return }
        $deadline = [DateTime]::UtcNow.AddMinutes(7)
        $next = $null
        while ([DateTime]::UtcNow -lt $deadline) {
            $next = Get-Process osir_client -ErrorAction SilentlyContinue |
                Where-Object { $_.Path -eq $exe -and $_.Id -ne $oldPid } |
                Select-Object -First 1
            if ($next) { break }
            Start-Sleep -Seconds 1
        }
        if (-not $next -or -not $old.HasExited) { throw 'Updater did not replace and relaunch the running application' }
        if (-not $usePublicFeed -and -not (Select-String -LiteralPath (Join-Path $out 'feed-transfers.log') -SimpleMatch 'candidate fully sent')) {
            throw 'The exact signed candidate was not downloaded from the test feed'
        }
    }
    Assert-Hash $exe $env:EXECUTABLE_SHA256
    Check-Window verify '0.1.18'
    $next.Refresh()
    if ($next.MainWindowHandle -eq 0 -or $next.MainWindowTitle -ne 'OSIR Client') {
        throw 'The installed application did not show a native OSIR Client window'
    }
    Check-Database verify
    if ($Scenario -in @('fresh','old-node','healthy-node')) { Confirm-ToolLifecycle }
    if ($Scenario -eq 'codex') {
        $before = @(Get-AppxPackage -Name 'OpenAI.Codex' -ErrorAction Stop)
        if ($before.Count -ne 0) { throw 'Preinstalled Codex is not a clean fixture' }
        try { Check-Window codex-install '0.1.18' }
        catch {
            Get-WinEvent -LogName Microsoft-Windows-AppXDeploymentServer/Operational -MaxEvents 20 -ErrorAction SilentlyContinue |
                Where-Object { $_.Level -le 3 } |
                ForEach-Object { Write-Host "AppX deployment event $($_.Id)" ([regex]::Matches($_.Message,'0x[0-9a-fA-F]{8}') | ForEach-Object Value) }
            throw
        }
        $actual = @(Get-AppxPackage -Name 'OpenAI.Codex' -ErrorAction Stop)
        if ($actual.Count -ne 1 -or $actual[0].PackageFamilyName -cne 'OpenAI.Codex_2p2nqsd0c76g0' -or
            $actual[0].Publisher -cne 'CN=50BDFD77-8903-4850-9FFE-6E8522F64D5B' -or
            [string]$actual[0].Version -ne '26.1212.4238.0' -or [string]$actual[0].Status -ne 'Ok') {
            throw 'System does not have the expected registered Codex MSIX'
        }
        $actual[0] | Select-Object PackageFamilyName, Version, Status, Architecture |
            ConvertTo-Json | Set-Content (Join-Path $out 'registered.json') -Encoding utf8NoBOM
        Stop-App
        $next = Start-Process $exe -PassThru
        Check-Window codex-recheck '0.1.18'
        Check-Database verify
    }
    @{
        passed = $true
        platform = 'windows-x86_64'
        sourceHead = $env:OSIR_SOURCE_HEAD
        sourceSha256 = $env:OSIR_SOURCE_SHA256
        baselineSha256 = if ($oldPid) { $baselineArtifact.sha256 } else { $null }
        fixtureDataVerified = [bool]$oldPid
        scenario = $Scenario
        fromVersion = if ($oldPid) { $baselineVersion } else { $null }
        toVersion = '0.1.18'
        oldPid = $oldPid
        newPid = $next.Id
        installerSha256 = $env:INSTALLER_SHA256
        installedExecutableSha256 = $env:EXECUTABLE_SHA256
        buildRun = $OriginalRun
        automaticRestart = [bool]$oldPid
        publicFeed = $usePublicFeed
        sourceDatabaseBackupVerified = ($Scenario -eq 'schema31')
        realRendererAndIpc = $true
    } | ConvertTo-Json | Set-Content (Join-Path $out 'result.json') -Encoding utf8NoBOM
} finally {
    Stop-App
    if (Test-Path Function:Restore-ToolEnvironment) { Restore-ToolEnvironment }
    foreach ($id in $owned) { $key.DeleteValue($id,$false) }
    $key.Dispose()
    if ($feedProcess -and -not $feedProcess.HasExited) { Stop-Process -Id $feedProcess.Id }
    if ($hostsBytes) { [IO.File]::WriteAllBytes($hostsPath, $hostsBytes); Clear-DnsClientCache }
    if ($certificateInstalled) {
        Write-Host 'Removing the disposable feed CA'
        Invoke-Certutil "-delstore Root $certificateThumbprint"
    }
}
