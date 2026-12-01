param([switch]$SkipBuild, [switch]$IncludeInjection)
$ErrorActionPreference = 'Stop'
. "$PSScriptRoot\env.ps1"
Push-Location (Split-Path -Parent $PSScriptRoot)
try {
    if (-not $SkipBuild) {
        & "$PSScriptRoot\build-phase4-dlls.ps1"
        & cargo build --locked -p ce-cli --bin cer-test-target --target i686-pc-windows-msvc
        if ($LASTEXITCODE -ne 0) { throw 'x86 fixture build failed' }
    }
    foreach ($backend in @('lua53','lua54')) {
        & cargo test --locked -p ce-cli --no-default-features --features $backend --test dll_e2e -- --ignored --test-threads=1
        if ($LASTEXITCODE -ne 0) { throw "DLL acceptance failed: $backend" }
    }
    if ($IncludeInjection) {
        foreach ($scenario in @('success','load-failure','missing-export','target-exit','timeout')) {
            & "$PSScriptRoot\run-injection-prototype.ps1" -Scenario $scenario -SkipBuild:$SkipBuild
        }
    }
} finally { Pop-Location }
