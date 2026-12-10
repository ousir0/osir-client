# Diagnostic only. The signed candidate must pass separately on disposable runners.
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if (-not $IsWindows -or $env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_OS -ne 'Windows') {
    throw 'A disposable GitHub-hosted Windows runner is required'
}
$legacy = Join-Path $env:WINDIR 'System32/WindowsPowerShell/v1.0/powershell.exe'
$temporary = Join-Path $env:RUNNER_TEMP ('claude-bootstrap-' + [guid]::NewGuid())
New-Item -ItemType Directory $temporary | Out-Null
try {
    $installer = Join-Path $temporary 'install.ps1'
    Invoke-WebRequest -Uri 'https://claude.ai/install.ps1' -OutFile $installer
    $info = [Diagnostics.ProcessStartInfo]::new($legacy)
    $info.UseShellExecute = $false
    $info.Environment.Remove('PSModulePath') | Out-Null
    foreach ($argument in @('-NoProfile','-NonInteractive','-ExecutionPolicy','Bypass','-File',$installer)) {
        $info.ArgumentList.Add($argument)
    }
    $process = [Diagnostics.Process]::Start($info)
    try {
        if (-not $process.WaitForExit(240000)) {
            $process.Kill($true)
            throw 'Official installer timed out'
        }
        if ($process.ExitCode -ne 0) { throw "Official installer returned $($process.ExitCode)" }
    } finally { $process.Dispose() }
    $cli = Join-Path $env:USERPROFILE '.local/bin/claude.exe'
    $version = & $cli --version
    if ($LASTEXITCODE -ne 0 -or ($version -join ' ') -notmatch '^\d+\.\d+\.\d+') {
        throw 'Claude failed its standalone version check'
    }
    Write-Host "Official installer completed with Windows PowerShell module discovery: $version"
} finally { Remove-Item -LiteralPath $temporary -Recurse -Force }
