param([ValidateSet('lua53','lua54')][string]$Backend='lua53', [string]$EvidenceDirectory="$PSScriptRoot\..\target\phase6")
$ErrorActionPreference='Stop'
$PSNativeCommandUseErrorActionPreference=$false
if ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted') { throw 'Phase 6 runtime acceptance requires a GitHub-hosted runner' }
. "$PSScriptRoot\env.ps1"
Push-Location (Split-Path -Parent $PSScriptRoot)
try {
    New-Item -ItemType Directory -Path $EvidenceDirectory -Force | Out-Null
    & cargo build --locked --workspace --no-default-features --features "ce-cli/$Backend,ce-lua/$Backend"
    if ($LASTEXITCODE -ne 0) { throw 'Phase 6 host build failed' }
    $log=Join-Path $EvidenceDirectory "runtime-$Backend.log"
    & cargo test --locked -p ce-cli --no-default-features --features $Backend --test phase6_e2e -- --ignored --test-threads=1 --color never 2>&1 | Tee-Object -FilePath $log
    $code=$LASTEXITCODE
    $text=Get-Content -LiteralPath $log -Raw
    $passed=$code -eq 0 -and $text -match 'test result: ok\. 4 passed; 0 failed; 0 ignored;'
    [ordered]@{
        suite='phase6_e2e'; backend=$Backend; verified=$passed; exit_code=$code; expected_tests=4
        runtime_executed=$true; source_revision=(& git rev-parse HEAD); run_id=$env:GITHUB_RUN_ID; run_attempt=$env:GITHUB_RUN_ATTEMPT
        architectures=@('x86','x64'); dll_modes=@('isolated','inproc','injected'); injected_architecture='x64'
    } | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $EvidenceDirectory "runtime-$Backend.json") -Encoding utf8
    if ($env:GITHUB_STEP_SUMMARY) { "Phase 6 ($Backend): verified=$passed, expected 4 tests; full region boundaries, fixed/rediscover refresh and DLL metadata API." | Add-Content -LiteralPath $env:GITHUB_STEP_SUMMARY }
    if (-not $passed) { throw "Phase 6 runtime acceptance failed: $Backend (see $log)" }
} finally { Pop-Location }
