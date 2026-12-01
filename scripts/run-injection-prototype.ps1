param(
    [ValidateSet('success','load-failure','missing-export','target-exit','timeout')][string]$Scenario = 'success',
    [switch]$SkipBuild,
    [string]$Evidence = "$PSScriptRoot\..\target\phase4\injection-$Scenario.json"
)
$ErrorActionPreference = 'Stop'
# Negative scenarios intentionally return a nonzero native exit code; validate
# their protocol/error below instead of treating that code alone as a failure.
$PSNativeCommandUseErrorActionPreference = $false
. "$PSScriptRoot\env.ps1"
Push-Location (Split-Path -Parent $PSScriptRoot)
try {
    if (-not $SkipBuild) {
        & "$PSScriptRoot\build-phase4-dlls.ps1"
        & cargo build --locked -p ce-cli --bin cer-test-target
        if ($LASTEXITCODE -ne 0) { throw 'Fixture build failed' }
        & cargo build --locked -p ce-native --example inject_probe
        if ($LASTEXITCODE -ne 0) { throw 'Prototype build failed' }
    }
    New-Item -ItemType Directory -Path (Split-Path -Parent $Evidence) -Force | Out-Null
    $result = & ./target/debug/examples/inject_probe.exe --dll ./target/phase4/dlls/probe.dll --target ./target/debug/cer-test-target.exe --scenario $Scenario 2> "$Evidence.stderr.log"
    $code = $LASTEXITCODE
    $result | Set-Content -LiteralPath $Evidence -Encoding utf8
    $data = $result | ConvertFrom-Json
    if ($data.scenario -ne $Scenario -or $data.target_pid -le 0) { throw 'Probe identity/scenario is missing or mismatched' }
    if (-not $data.target_reaped) { throw 'Prototype did not confirm target cleanup' }
    if (Get-Process -Id $data.target_pid -ErrorAction SilentlyContinue) { throw 'Owned target is still running after cleanup' }
    if ($Scenario -eq 'success') {
        if ($code -ne 0 -or $data.probe.executed_pid -ne $data.target_pid -or $data.probe.before -ne 123456 -or $data.probe.after -ne 654321 -or $data.probe.status -ne 0 -or -not $data.dll_unloaded -or $data.target_response.value -ne 654321 -or $data.remote_allocations_freed -ne 2 -or $data.remote_threads_completed -ne 3) { throw 'Prototype acceptance failed' }
    } else {
        $expected = @{ 'load-failure'='remote loader did not load'; 'missing-export'='is missing'; 'target-exit'='target exited'; 'timeout'='timed out' }[$Scenario]
        if ($code -eq 0 -or $data.error -notlike "*$expected*") { throw 'Expected failure was not observed' }
    }
    if ($env:GITHUB_STEP_SUMMARY) {
        "Controlled x64 probe ($Scenario): accepted, native exit=$code, owned target reaped. See the JSON and stderr artifacts." | Add-Content -LiteralPath $env:GITHUB_STEP_SUMMARY
    }
    Write-Host "Evidence: $Evidence"
    # GitHub's pwsh wrapper propagates LASTEXITCODE. A validated negative case
    # must pass, while unexpected failures above still throw and fail the step.
    $global:LASTEXITCODE = 0
} finally { Pop-Location }
