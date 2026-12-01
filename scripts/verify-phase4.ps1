param(
    [switch]$SkipBuild,
    [switch]$IncludeInjection,
    [ValidateSet('lua53','lua54')][string[]]$Backend = @('lua53','lua54'),
    [string]$EvidenceDirectory = "$PSScriptRoot\..\target\phase4"
)
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false
. "$PSScriptRoot\env.ps1"
Push-Location (Split-Path -Parent $PSScriptRoot)
try {
    if (-not $SkipBuild) {
        & "$PSScriptRoot\build-phase4-dlls.ps1"
        & cargo build --locked -p ce-cli --bin cer-test-target --target i686-pc-windows-msvc
        if ($LASTEXITCODE -ne 0) { throw 'x86 fixture build failed' }
    }
    New-Item -ItemType Directory -Path $EvidenceDirectory -Force | Out-Null
    foreach ($lua in $Backend) {
        $log = Join-Path $EvidenceDirectory "dll-$lua.log"
        & cargo test --locked -p ce-cli --no-default-features --features $lua --test dll_e2e -- --ignored --test-threads=1 --color never 2>&1 | Tee-Object -FilePath $log
        $code = $LASTEXITCODE
        # A zero exit with no tests (for example a wrong architecture) is not acceptance.
        $passed = $code -eq 0 -and (Get-Content -LiteralPath $log -Raw) -match 'test result: ok\. 4 passed; 0 failed; 0 ignored;'
        [ordered]@{
            suite = 'dll_e2e'; backend = $lua; verified = $passed; exit_code = $code
            expected_tests = 4; runtime_executed = $true
            source_revision = $env:GITHUB_SHA; run_id = $env:GITHUB_RUN_ID; run_attempt = $env:GITHUB_RUN_ATTEMPT
        } | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $EvidenceDirectory "dll-$lua.json") -Encoding utf8
        if ($env:GITHUB_STEP_SUMMARY) {
            "DLL runtime ($lua): verified=$passed, exit=$code; expected 4 tests, both hosts and x64/x86 targets." | Add-Content -LiteralPath $env:GITHUB_STEP_SUMMARY
        }
        if (-not $passed) { throw "DLL acceptance failed: $lua (see $log)" }
    }
    if ($IncludeInjection) {
        if (-not $SkipBuild) {
            & cargo build --locked -p ce-cli --bin cer-test-target
            if ($LASTEXITCODE -ne 0) { throw 'x64 fixture build failed' }
            & cargo build --locked -p ce-native --example inject_probe
            if ($LASTEXITCODE -ne 0) { throw 'Prototype build failed' }
        }
        foreach ($scenario in @('success','load-failure','missing-export','target-exit','timeout')) {
            & "$PSScriptRoot\run-injection-prototype.ps1" -Scenario $scenario -SkipBuild -Evidence (Join-Path $EvidenceDirectory "injection-$scenario.json")
        }
    }
} finally { Pop-Location }
