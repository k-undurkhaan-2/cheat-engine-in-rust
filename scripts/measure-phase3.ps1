param(
    [string]$Executable = "$PSScriptRoot\..\target\dist\cer\cer.exe",
    [ValidateSet('5.3','5.4')][string]$LuaVersion = '5.3',
    [int[]]$SizesMiB = @(64,256,1024),
    [int]$Repeats = 3,
    [string]$Output = "$PSScriptRoot\..\target\benchmarks\phase3-features.json"
)
$ErrorActionPreference = 'Stop'
$executablePath = (Resolve-Path -LiteralPath $Executable).Path
$backendPath = Join-Path (Split-Path -Parent $executablePath) $(if ($LuaVersion -eq '5.4') { 'cer-lua54.exe' } else { 'cer.exe' })
$runtime = & $executablePath --lua-version $LuaVersion --json runtime | ConvertFrom-Json
if ($LASTEXITCODE -ne 0 -or $runtime.lua_version -ne $LuaVersion) { throw 'Runtime selection failed' }
$samples = [System.Collections.Generic.List[object]]::new()
foreach ($size in $SizesMiB) {
    foreach ($repeat in 1..$Repeats) {
        Write-Host "Phase 3: Lua $LuaVersion, $size MiB, $repeat/$Repeats"
        $raw = & $Executable --lua-version $LuaVersion --json bench-worker --size $size --scenario phase3 --workers 4
        if ($LASTEXITCODE -ne 0) { throw "Phase 3 benchmark failed: $LASTEXITCODE" }
        $sample = ($raw -join "`n") | ConvertFrom-Json
        foreach ($stage in $sample.stages) {
            if ($stage.operation -in @('greater-than', 'increased-by', 'rounded')) {
                if (-not $stage.data.complete -or $stage.data.unreadable_bytes -ne 0 -or $stage.data.matches -lt ([long]$size * 16)) {
                    throw "Incomplete or incorrect scan sample: $($stage.operation)"
                }
                if ($stage.operation -eq 'increased-by' -and $stage.data.matches -ne ([long]$size * 16)) {
                    throw 'Incorrect seeded delta count'
                }
            }
        }
        $sample | Add-Member -NotePropertyName repeat -NotePropertyValue $repeat
        $samples.Add($sample)
    }
}
$report = [ordered]@{ schema_version=1; source_revision=(git rev-parse HEAD); source_dirty=(@(git status --porcelain).Count -gt 0); executable_sha256=(Get-FileHash -LiteralPath $backendPath -Algorithm SHA256).Hash; launcher_sha256=(Get-FileHash -LiteralPath $executablePath -Algorithm SHA256).Hash; runtime=$runtime; lua_version=$LuaVersion; timestamp=(Get-Date).ToString('o'); processor=$env:PROCESSOR_IDENTIFIER; results=@($samples.ToArray()); notes='Release; fixed seed; fresh process per repetition. Setup excluded from stage times. Peak working set is the process lifetime peak. Sparse pages include at least one seeded result per 64 KiB. Pointer map scans every source byte with 4096-byte slot alignment and one known path per 64 KiB; result depth is one to bound output size. API calls use 100000 reads; CT batches use 10000 records. Disk fields in pointer metadata are logical bytes and a conservative staging upper bound.' }
[System.IO.Directory]::CreateDirectory((Split-Path -Parent ([System.IO.Path]::GetFullPath($Output)))) | Out-Null
$report | ConvertTo-Json -Depth 20 | Set-Content -LiteralPath $Output -Encoding utf8
