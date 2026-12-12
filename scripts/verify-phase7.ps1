param([ValidateSet('lua53','lua54')][string]$Backend='lua53', [string]$EvidenceDirectory="$PSScriptRoot\..\target\phase7")
$ErrorActionPreference='Stop'
$PSNativeCommandUseErrorActionPreference=$false
if ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted') { throw 'Phase 7 runtime acceptance requires a GitHub-hosted runner' }
. "$PSScriptRoot\env.ps1"
Push-Location (Split-Path -Parent $PSScriptRoot)
try {
    New-Item -ItemType Directory -Path $EvidenceDirectory -Force | Out-Null
    $metadata = (& cargo metadata --locked --no-deps --format-version 1 | ConvertFrom-Json)
    if ($LASTEXITCODE -ne 0) { throw 'Cannot read workspace version' }
    $versions = @($metadata.packages | Where-Object { $_.id -in $metadata.workspace_members } | Select-Object -ExpandProperty version -Unique)
    if ($versions.Count -ne 1) { throw 'Workspace crate versions differ' }
    $expectedNames = @(Get-Content -LiteralPath "$PSScriptRoot/phase7-tests.json" -Raw | ConvertFrom-Json)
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
    $actualNames = @([regex]::Matches($text, '(?m)^test (\S+) \.\.\. (?:ok|FAILED)\s*$') | ForEach-Object { $_.Groups[1].Value })
    $nameDifferences = @(Compare-Object ($expectedNames | Sort-Object) ($actualNames | Sort-Object))
    $expected=$expectedNames.Count
    $passed=$code -eq 0 -and $actual -eq $expected -and $passedTests -eq $expected -and $failedTests -eq 0 -and $ignoredTests -eq 0 -and $nameDifferences.Count -eq 0
    [ordered]@{
        suite='phase7_e2e'; backend=$Backend; verified=$passed; exit_code=$code; expected_tests=$expected; actual_tests=$actual
        expected_test_names=$expectedNames; actual_test_names=$actualNames
        passed_tests=$passedTests; failed_tests=$failedTests; ignored_tests=$ignoredTests
        runtime_executed=$true; source_revision=(& git rev-parse HEAD); run_id=$env:GITHUB_RUN_ID; run_attempt=$env:GITHUB_RUN_ATTEMPT
        architectures=@('x86','x64'); native_architecture='x64'; x86_native_rejected=$true; version=$versions[0]
        features=@('globalalloc','reassemble','align','include','architecture','struct','luacall','loadbinary','loadlibrary','createthread','createthreadandwait')
    } | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath (Join-Path $EvidenceDirectory "runtime-$Backend.json") -Encoding utf8
    if ($env:GITHUB_STEP_SUMMARY) { "Phase 7 $($versions[0]) ($Backend): verified=$passed, $actual / $expected tests; x86/x64 scripts, x64 tracked execution, CLI/Lua/CT and lifecycle recovery." | Add-Content -LiteralPath $env:GITHUB_STEP_SUMMARY }
    if (-not $passed) { throw "Phase 7 runtime acceptance failed: $Backend (see $log)" }
} finally { Pop-Location }
