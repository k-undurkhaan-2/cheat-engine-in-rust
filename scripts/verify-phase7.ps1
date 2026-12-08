param([ValidateSet('lua53','lua54')][string]$Backend='lua53', [string]$EvidenceDirectory="$PSScriptRoot\..\target\phase7")
$ErrorActionPreference='Stop'
$PSNativeCommandUseErrorActionPreference=$false
if ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted') { throw 'Phase 7 runtime acceptance requires a GitHub-hosted runner' }
. "$PSScriptRoot\env.ps1"
Push-Location (Split-Path -Parent $PSScriptRoot)
try {
    New-Item -ItemType Directory -Path $EvidenceDirectory -Force | Out-Null
    & cargo build --locked -p ce-cli --bin cer-test-target --target i686-pc-windows-msvc
    if ($LASTEXITCODE -ne 0) { throw 'Phase 7 x86 fixture build failed' }
    $log=Join-Path $EvidenceDirectory "runtime-$Backend.log"
    & cargo test --locked -p ce-cli --no-default-features --features $Backend --test phase7_e2e -- --ignored --test-threads=1 --color never 2>&1 | Tee-Object -FilePath $log
    $code=$LASTEXITCODE
    $text=Get-Content -LiteralPath $log -Raw
    $actual=0; $passedTests=0; $failedTests=0; $ignoredTests=0
    if ($text -match 'test result: (?:ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored;') {
        $passedTests=[int]$Matches[1]; $failedTests=[int]$Matches[2]; $ignoredTests=[int]$Matches[3]
        $actual=$passedTests+$failedTests
    }
    $passed=$code -eq 0 -and $actual -eq 5 -and $passedTests -eq 5 -and $failedTests -eq 0 -and $ignoredTests -eq 0
    [ordered]@{
        suite='phase7_e2e'; backend=$Backend; verified=$passed; exit_code=$code; expected_tests=5; actual_tests=$actual
        passed_tests=$passedTests; failed_tests=$failedTests; ignored_tests=$ignoredTests
        runtime_executed=$true; source_revision=(& git rev-parse HEAD); run_id=$env:GITHUB_RUN_ID; run_attempt=$env:GITHUB_RUN_ATTEMPT
        architectures=@('x86','x64'); version='0.7.0'; features=@('globalalloc','reassemble','align','include')
    } | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $EvidenceDirectory "runtime-$Backend.json") -Encoding utf8
    if ($env:GITHUB_STEP_SUMMARY) { "Phase 7 ($Backend): verified=$passed, $actual / 5 tests; x86/x64 relocation, shared allocations, static includes, CLI and lifecycle cleanup." | Add-Content -LiteralPath $env:GITHUB_STEP_SUMMARY }
    if (-not $passed) { throw "Phase 7 runtime acceptance failed: $Backend (see $log)" }
} finally { Pop-Location }
