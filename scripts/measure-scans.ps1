param(
    [string]$Executable = "$PSScriptRoot\..\target\release\cer.exe",
    [string]$Label = 'scan-measurement',
    [string]$SourceRevision = '',
    [int[]]$SizesMiB = @(64, 256, 1024),
    [ValidateSet('exact', 'exact-f32', 'unknown', 'changed', 'dense')]
    [string[]]$Scenarios = @('exact-f32'),
    [ValidateRange(1, 1000)][int]$Repeats = 3,
    [ValidateRange(1, 64)][int]$Workers = 4,
    [string]$Output = "$PSScriptRoot\..\target\benchmarks\scan-measurement.json"
)

$ErrorActionPreference = 'Stop'
$executablePath = (Resolve-Path -LiteralPath $Executable).Path
$outputPath = [System.IO.Path]::GetFullPath($Output)
$revision = git -C "$PSScriptRoot\.." rev-parse HEAD
$dirty = @(git -C "$PSScriptRoot\.." status --porcelain).Count -gt 0
if (-not $SourceRevision) { $SourceRevision = $revision }
$report = [ordered]@{
    schema_version = 1
    label = $Label
    source_revision = $SourceRevision
    checkout_revision = $revision
    checkout_dirty_at_start = $dirty
    executable_sha256 = (Get-FileHash -LiteralPath $executablePath -Algorithm SHA256).Hash
    started_at = (Get-Date).ToString('o')
    host = $env:COMPUTERNAME
    processor = $env:PROCESSOR_IDENTIFIER
    logical_cpus = [Environment]::ProcessorCount
    os_version = [Environment]::OSVersion.VersionString
    workers = $Workers
    repeats = $Repeats
    notes = 'Release executable required. Fresh worker and fixed-seed target per sample; target setup is excluded. OS filesystem caches are not flushed. Worker phase times overlap and are not CPU time. Snapshots are on the current working directory volume.'
    results = @()
}
$rows = [System.Collections.Generic.List[object]]::new()
foreach ($sizeMiB in $SizesMiB) {
    if ($sizeMiB -lt 1) { throw 'Dataset size must be positive' }
    foreach ($scenario in $Scenarios) {
        $length = [uint64]$sizeMiB * 1024 * 1024
        $expectedMatches = switch ($scenario) {
            'exact' { 1 }
            'exact-f32' { $length / (64 * 1024) }
            'unknown' { $length / 4 }
            'changed' { $length / 4096 }
            'dense' { $length - 29 }
        }
        for ($repeat = 1; $repeat -le $Repeats; $repeat++) {
            Write-Host "$Label`: $sizeMiB MiB $scenario, repetition $repeat/$Repeats"
            $raw = & $executablePath --json bench-worker --size $sizeMiB --scenario $scenario --workers $Workers
            if ($LASTEXITCODE -ne 0) { throw "Benchmark failed: $scenario, exit $LASTEXITCODE" }
            $sample = ($raw -join "`n") | ConvertFrom-Json
            if (-not $sample.stats.complete -or $sample.stats.unreadable_bytes -ne 0) {
                throw "Incomplete benchmark scan: $scenario"
            }
            if ($sample.stats.matches -ne $expectedMatches) {
                throw "Unexpected result count: $scenario, expected $expectedMatches, got $($sample.stats.matches)"
            }
            $sample | Add-Member -NotePropertyName repeat -NotePropertyValue $repeat
            $rows.Add($sample)
            Write-Host ('  {0:N3} s, {1:N2} MiB/s, {2} matches, {3} snapshot bytes' -f $sample.stats.elapsed_seconds, $sample.throughput_mib_s, $sample.stats.matches, $sample.stats.snapshot_bytes)
        }
    }
}
$report.results = @($rows.ToArray())
$report.completed_at = (Get-Date).ToString('o')
[System.IO.Directory]::CreateDirectory((Split-Path -Parent $outputPath)) | Out-Null
$report | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath $outputPath -Encoding utf8
$csvPath = [System.IO.Path]::ChangeExtension($outputPath, '.csv')
$rows | ForEach-Object {
    [pscustomobject][ordered]@{
        scenario = $_.scenario
        size_mib = $_.size_mib
        repeat = $_.repeat
        workers = $_.workers
        elapsed_seconds = $_.stats.elapsed_seconds
        throughput_mib_s = $_.throughput_mib_s
        cpu_seconds = $_.cpu_seconds
        peak_working_set = $_.peak_working_set
        private_bytes = $_.private_bytes
        matches = $_.stats.matches
        complete = $_.stats.complete
        unreadable_bytes = $_.stats.unreadable_bytes
        snapshot_bytes = $_.stats.snapshot_bytes
        peak_snapshot_bytes = $_.stats.peak_snapshot_bytes
        worker_read_seconds = $_.stats.worker_timings.read_seconds
        worker_match_seconds = $_.stats.worker_timings.match_seconds
        worker_snapshot_seconds = $_.stats.worker_timings.snapshot_seconds
    }
} | Export-Csv -LiteralPath $csvPath -NoTypeInformation -Encoding utf8
Write-Host "JSON: $outputPath"
Write-Host "CSV: $csvPath"
