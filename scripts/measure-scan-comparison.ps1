param(
    [string]$BeforeExecutable = 'target/phase3-baseline-build/release/cer.exe',
    [string]$AfterExecutable = 'target/dist/cer/cer.exe',
    [string]$BeforeReport = 'docs/benchmarks/phase3/before.json',
    [string]$AfterReport = 'docs/benchmarks/phase3/after.json',
    [string]$OutputPrefix = 'docs/benchmarks/phase3/retest',
    [string[]]$AdditionalCells = @('exact:1024'),
    [switch]$OnlyAdditionalCells,
    [switch]$AllowSubset,
    [int]$Repeats = 3
)
$ErrorActionPreference = 'Stop'
function Median($values) { $ordered = @($values | Sort-Object); $ordered[[int][Math]::Floor($ordered.Count / 2)] }
$before = Get-Content -LiteralPath $BeforeReport -Raw | ConvertFrom-Json
$after = Get-Content -LiteralPath $AfterReport -Raw | ConvertFrom-Json
$cells = [System.Collections.Generic.List[object]]::new()
foreach ($group in ($before.results | Group-Object scenario,size_mib)) {
    $sample = $group.Group[0]
    $oldMedian = Median @($group.Group | ForEach-Object { $_.stats.elapsed_seconds })
    $newRows = @($after.results | Where-Object { $_.scenario -eq $sample.scenario -and $_.size_mib -eq $sample.size_mib })
    if ($newRows.Count -eq 0) {
        if ($AllowSubset) { continue }
        throw "Missing comparison cell: $($group.Name)"
    }
    $newMedian = Median @($newRows | ForEach-Object { $_.stats.elapsed_seconds })
    if ((-not $OnlyAdditionalCells -and $newMedian -gt $oldMedian * 1.1) -or $AdditionalCells -contains "$($sample.scenario):$($sample.size_mib)") {
        $cells.Add($sample)
    }
}
$executables = @((Resolve-Path -LiteralPath $BeforeExecutable).Path, (Resolve-Path -LiteralPath $AfterExecutable).Path)
$rows = @([System.Collections.Generic.List[object]]::new(), [System.Collections.Generic.List[object]]::new())
foreach ($cell in $cells) {
    for ($repeat = 1; $repeat -le $Repeats; $repeat++) {
        $order = if ($repeat % 2) { @(0,1) } else { @(1,0) }
        foreach ($side in $order) {
            Write-Host "Paired comparison: $($cell.scenario), $($cell.size_mib) MiB, repetition $repeat/$Repeats, side $side"
            $raw = & $executables[$side] --json bench-worker --size $cell.size_mib --scenario $cell.scenario --workers 4
            if ($LASTEXITCODE -ne 0) { throw "Benchmark failed: $LASTEXITCODE" }
            $sample = ($raw -join "`n") | ConvertFrom-Json
            if (-not $sample.stats.complete -or $sample.stats.unreadable_bytes -ne 0 -or $sample.stats.matches -ne $cell.stats.matches) { throw 'Invalid comparison sample' }
            $sample | Add-Member -NotePropertyName repeat -NotePropertyValue $repeat
            $sample | Add-Member -NotePropertyName order_in_pair -NotePropertyValue ([Array]::IndexOf($order,$side) + 1)
            $rows[$side].Add($sample)
            Write-Host ('  {0:N4} s; CPU {1:N4} s' -f $sample.stats.elapsed_seconds,$sample.cpu_seconds)
        }
    }
}
foreach ($side in @(0,1)) {
    $suffix = if ($side -eq 0) { 'before' } else { 'after' }
    $revision = if ($side -eq 0) { '4cf6246' } else { git rev-parse HEAD }
    $report = [ordered]@{ schema_version=1; source_revision=$revision; executable_sha256=(Get-FileHash -LiteralPath $executables[$side] -Algorithm SHA256).Hash; timestamp=(Get-Date).ToString('o'); processor=$env:PROCESSOR_IDENTIFIER; repeats=$Repeats; only_explicit_cells=[bool]$OnlyAdditionalCells; allow_subset=[bool]$AllowSubset; comparison_inputs=@($BeforeReport,$AfterReport); notes='Paired old/new samples with alternating execution order. No compilation or other test suite overlaps this run. Fresh fixed-seed target per sample, four workers, same volume and no filesystem cache flush. Cells are selected from elapsed-time regressions above 10 percent and/or explicitly requested controls.'; results=@($rows[$side].ToArray()) }
    $path = [System.IO.Path]::GetFullPath("$OutputPrefix-$suffix.json")
    [System.IO.Directory]::CreateDirectory((Split-Path -Parent $path)) | Out-Null
    $report | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath $path -Encoding utf8
}
