param(
    [ValidateSet('success','load-failure','missing-export','target-exit','timeout')][string]$Scenario = 'success',
    [switch]$SkipBuild,
    [string]$Evidence = "$PSScriptRoot\..\target\phase4\injection-$Scenario.json"
)
$ErrorActionPreference = 'Stop'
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
    $result = & ./target/debug/examples/inject_probe.exe --dll ./target/phase4/dlls/probe.dll --target ./target/debug/cer-test-target.exe --scenario $Scenario
    $code = $LASTEXITCODE
    New-Item -ItemType Directory -Path (Split-Path -Parent $Evidence) -Force | Out-Null
    $result | Set-Content -LiteralPath $Evidence -Encoding utf8
    $data = $result | ConvertFrom-Json
    if (-not $data.target_reaped) { throw 'Prototype did not confirm target cleanup' }
    if ($Scenario -eq 'success') {
        if ($code -ne 0 -or $data.probe.executed_pid -ne $data.target_pid -or $data.probe.before -ne 123456 -or $data.probe.after -ne 654321 -or $data.probe.status -ne 0 -or -not $data.dll_unloaded -or $data.target_response.value -ne 654321 -or $data.remote_allocations_freed -ne 2 -or $data.remote_threads_completed -ne 3) { throw 'Prototype acceptance failed' }
    } else {
        $expected = @{ 'load-failure'='remote loader did not load'; 'missing-export'='is missing'; 'target-exit'='target exited'; 'timeout'='timed out' }[$Scenario]
        if ($code -eq 0 -or $data.error -notlike "*$expected*") { throw 'Expected failure was not observed' }
    }
    Write-Host "Evidence: $Evidence"
} finally { Pop-Location }
