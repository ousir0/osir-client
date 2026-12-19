# All registry changes apply only to a disposable GitHub-hosted runner.
function Initialize-ToolEnvironment {
    $script:nodeDriver = (Get-Command node.exe).Source
    $script:originalProcessPath = $env:Path
    $script:environmentKeys = [System.Collections.Generic.List[object]]::new()
    $script:geminiManaged = Join-Path $env:LOCALAPPDATA 'OSIR/cli/gemini-node24'
    $script:claudeNative = Join-Path $env:USERPROFILE '.local/bin/claude.exe'
    foreach ($entry in @($geminiManaged, $claudeNative, (Join-Path $env:APPDATA 'npm/gemini.cmd'), (Join-Path $env:APPDATA 'npm/claude.cmd'))) {
        if (Test-Path $entry) { throw "Runner already contains a CLI installation or npm home" }
    }
    $git = (Get-Command git.exe).Source
    $gitDirectory = Split-Path -Parent (Split-Path -Parent $git)
    $gitBash = Join-Path $gitDirectory 'bin/bash.exe'
    if (-not (Test-Path $gitBash)) { throw 'The runner does not have Git Bash' }

    $systemPath = @(
        (Join-Path $env:WINDIR 'System32'),
        $env:WINDIR,
        (Join-Path $env:WINDIR 'System32/WindowsPowerShell/v1.0'),
        (Join-Path $gitDirectory 'cmd'),
        (Join-Path $gitDirectory 'bin'),
        (Split-Path -Parent (Get-Command python.exe).Source)
    ) -join ';'
    $script:npmHome = Join-Path $root 'npm'
    $env:npm_config_prefix = $npmHome
    $cliPath = "$script:npmHome;$systemPath"
    if ($Scenario -ne 'fresh') {
        if ($Scenario -eq 'old-node') {
            $version = '18.20.8'
            $nodeHash = '1a1e40260a6facba83636e4cd0ba01eb5bd1386896824b36645afba44857384a'
        } else {
            $version = '24.24.0'
            $nodeHash = '97cde0e6f2bfc44422cdb37ea507ca06f257b8bd70852ee532d44684e46561fc'
        }
        $file = "node-v$version-win-x64"
        $zip = Join-Path $root 'node.zip'
        & "$env:WINDIR/System32/curl.exe" --fail --silent --show-error --retry 2 --max-time 180 --output $zip "https://nodejs.org/dist/v$version/$file.zip"
        if ($LASTEXITCODE -ne 0) { throw 'Official Node fixture download failed' }
        Assert-Hash $zip $nodeHash
        Expand-Archive -LiteralPath $zip -DestinationPath $root
        $script:systemNode = Join-Path $root $file
        $cliPath = "$systemNode;$cliPath"
    }
    $env:Path = $cliPath
    foreach ($pair in @(
        @{ Hive = [Microsoft.Win32.Registry]::CurrentUser; Key = 'Environment' },
        @{ Hive = [Microsoft.Win32.Registry]::LocalMachine; Key = 'SYSTEM\CurrentControlSet\Control\Session Manager\Environment' }
    )) {
        $key = $pair.Hive.OpenSubKey($pair.Key, $true)
        $existing = $key.GetValue('Path', $null, [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
        $kind = if ($null -ne $existing) { $key.GetValueKind('Path') } else { $null }
        $environmentKeys.Add(@{ Key = $key; Value = $existing; Kind = $kind })
        $key.SetValue('Path', $cliPath, [Microsoft.Win32.RegistryValueKind]::String)
    }
    if ($Scenario -eq 'fresh') {
        if (Get-Command node.exe,npm.cmd -ErrorAction SilentlyContinue) { throw 'Node-free scenario still sees npm or Node' }
    } else {
        $resolvedVersion = & node.exe --version
        if ($LASTEXITCODE -ne 0 -or $resolvedVersion -ne "v$version") { throw 'Runner resolved an unexpected Node runtime' }
        if ($Scenario -eq 'old-node') {
            # Install a real npm copy that Node 18 cannot run, as after a broken upgrade.
            & (Join-Path $systemNode 'npm.cmd') install --global --no-audit --no-fund '@google/gemini-cli@0.73.0'
            if ($LASTEXITCODE -ne 0 -or -not (Test-Path (Join-Path $npmHome 'gemini.cmd'))) {
                throw 'Could not create the legacy Gemini installation'
            }
        }
    }
    $env:OSIR_TEST_NODE_CASE = $Scenario
    $env:OSIR_TEST_GEMINI_GLOBAL = (Join-Path $npmHome 'gemini.cmd')
    $env:OSIR_TEST_GEMINI_MANAGED = (Join-Path $geminiManaged 'gemini.cmd')
    $env:OSIR_TEST_CLAUDE_NATIVE = $claudeNative
}

function Restore-ToolEnvironment {
    if (Test-Path Variable:originalProcessPath) { $env:Path = $originalProcessPath }
    if (Test-Path Variable:environmentKeys) {
        foreach ($saved in $environmentKeys) {
            if ($null -eq $saved.Value) { $saved.Key.DeleteValue('Path',$false) }
            else { $saved.Key.SetValue('Path',$saved.Value,$saved.Kind) }
            $saved.Key.Dispose()
        }
    }
}

function Confirm-ToolLifecycle {
    try {
        Check-Window tools '0.1.18'
    } catch {
        Write-Host "Gemini global entry present: $(Test-Path $env:OSIR_TEST_GEMINI_GLOBAL)"
        Write-Host "Gemini private entry present: $(Test-Path $env:OSIR_TEST_GEMINI_MANAGED)"
        Write-Host "Claude native entry present: $(Test-Path $claudeNative)"
        Write-Host "Git Bash explicit setting present: $([bool]$env:CLAUDE_CODE_GIT_BASH_PATH)"
        $legacyPowerShell = Join-Path $env:WINDIR 'System32/WindowsPowerShell/v1.0/powershell.exe'
        $installer = Join-Path $root 'claude-official-install.ps1'
        try {
            Invoke-WebRequest -Uri 'https://claude.ai/install.ps1' -OutFile $installer
            $info = [Diagnostics.ProcessStartInfo]::new($legacyPowerShell)
            $info.UseShellExecute = $false
            $info.RedirectStandardOutput = $true
            $info.RedirectStandardError = $true
            foreach ($argument in @('-NoProfile','-NonInteractive','-ExecutionPolicy','Bypass','-File',$installer)) {
                $info.ArgumentList.Add($argument)
            }
            $probe = [Diagnostics.Process]::Start($info)
            try {
                $stdout = $probe.StandardOutput.ReadToEndAsync()
                $stderr = $probe.StandardError.ReadToEndAsync()
                if ($probe.WaitForExit(120000)) {
                    Write-Host "Independent official installer exit code: $($probe.ExitCode)"
                    foreach ($stream in @($stdout.Result,$stderr.Result)) {
                        ($stream -split '\r?\n' | Where-Object { $_ -match 'failed|error|security|Git Bash|install|HTTP|TLS|SSL|cannot' } |
                            Select-Object -First 16) | ForEach-Object { Write-Host $_.Substring(0,[Math]::Min(240,$_.Length)) }
                    }
                } else {
                    $probe.Kill($true)
                    Write-Host 'Independent official installer timed out'
                }
            } finally { $probe.Dispose() }
        } catch {
            Write-Host "Independent official installer probe failed: $($_.Exception.GetType().Name)"
        }
        throw
    }
    $result = Get-Content -LiteralPath (Join-Path $out 'tool-versions.json') -Raw | ConvertFrom-Json
    if ($Scenario -eq 'healthy-node') {
        if (Test-Path $geminiManaged) { throw 'Healthy npm was replaced instead of being reused' }
        $geminiEntry = $env:OSIR_TEST_GEMINI_GLOBAL
    } else {
        if ((& (Join-Path $geminiManaged 'node.exe') --version) -ne 'v24.24.0') {
            throw 'Gemini did not receive the pinned private runtime'
        }
        $geminiEntry = $env:OSIR_TEST_GEMINI_MANAGED
    }
    $geminiReported = & $geminiEntry --version
    if ($LASTEXITCODE -ne 0 -or (($geminiReported | Out-String) -notmatch [regex]::Escape($result.gemini))) {
        throw 'Gemini failed the independent version check'
    }
    if ($Scenario -eq 'fresh') {
        foreach ($cliName in @('opencode','dsh')) {
            $private = Join-Path $env:LOCALAPPDATA "OSIR/cli/$cliName-node24"
            if ((& (Join-Path $private 'node.exe') --version) -ne 'v24.24.0') { throw "Expected private Node for $cliName" }
            $reported = & (Join-Path $private "$cliName.cmd") --version
            if ($LASTEXITCODE -ne 0 -or (($reported | Out-String) -notmatch [regex]::Escape($result.$cliName))) {
                throw "Failed independent CLI check for $cliName"
            }
        }
    }
    $claudeReported = & $claudeNative --version
    if ($LASTEXITCODE -ne 0 -or (($claudeReported | Out-String) -notmatch [regex]::Escape($result.claude))) {
        throw 'Claude Code failed the independent version check'
    }

    # New OSIR processes must resolve the repaired installations even when a broken
    # launcher already occupies the first position on the user PATH.
    if ($Scenario -eq 'fresh') {
        Stop-App
        $shadow = New-Item -ItemType Directory (Join-Path $root 'shadow')
        '@exit /b 17' | Set-Content -Encoding ascii (Join-Path $shadow.FullName 'gemini.cmd')
        '@exit /b 18' | Set-Content -Encoding ascii (Join-Path $shadow.FullName 'claude.cmd')
        $env:Path = "$($shadow.FullName);$env:Path"
        $script:next = Start-Process $exe -PassThru
        Check-Window shadow '0.1.18'
    }
}
