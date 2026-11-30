param(
    [Parameter(Mandatory)][string]$BeforeExecutable,
    [Parameter(Mandatory)][string]$AfterExecutable,
    [string]$OutputDirectory = 'target/benchmarks/ci'
)
$ErrorActionPreference = 'Stop'
$outputPath = [System.IO.Path]::GetFullPath($OutputDirectory)
New-Item -ItemType Directory -Path $outputPath -Force | Out-Null
& python "$PSScriptRoot/capture-benchmark-environment.py" --output "$outputPath/environment.json"
if ($LASTEXITCODE -ne 0) { throw 'Environment capture failed' }
& "$PSScriptRoot/measure-scans.ps1" -Executable $BeforeExecutable -Label baseline -SourceRevision 4cf6246270ce5eccd7f640a8d5cd0abbf2b3ce4e -Scenarios exact,exact-f32,unknown,changed,dense -Output "$outputPath/before.json"
& "$PSScriptRoot/measure-scans.ps1" -Executable $AfterExecutable -Label current -Scenarios exact,exact-f32,unknown,changed,dense -Output "$outputPath/after.json"
& "$PSScriptRoot/measure-scan-comparison.ps1" -BeforeExecutable $BeforeExecutable -AfterExecutable $AfterExecutable -BeforeReport "$outputPath/before.json" -AfterReport "$outputPath/after.json" -AdditionalCells exact-f32:1024 -OutputPrefix "$outputPath/paired"
& "$PSScriptRoot/measure-scan-comparison.ps1" -BeforeExecutable $BeforeExecutable -AfterExecutable $AfterExecutable -BeforeReport "$outputPath/paired-before.json" -AfterReport "$outputPath/paired-after.json" -AdditionalCells @() -Repeats 9 -OutputPrefix "$outputPath/stability"
& python "$PSScriptRoot/report-clean-scans.py" --directory $outputPath
if ($LASTEXITCODE -ne 0) { throw 'Benchmark report failed validation' }
