param([string]$Output = "$PSScriptRoot\..\target\dist\cer", [switch]$SkipBuild, [switch]$SkipRuntimeVerification)
$ErrorActionPreference = 'Stop'
. "$PSScriptRoot\env.ps1"
$packageRoot = Split-Path -Parent $PSScriptRoot
Push-Location $packageRoot
try {
    foreach ($backend in @('lua53', 'lua54')) {
        if (-not $SkipBuild) {
            & cargo build --locked --workspace --release --no-default-features --features "ce-cli/$backend,ce-lua/$backend" --target-dir "target/$backend"
            if ($LASTEXITCODE -ne 0) { throw "Build failed: $backend" }
        }
    }
    if (-not $SkipBuild) { & "$PSScriptRoot\build-phase4-dlls.ps1" }
    New-Item -ItemType Directory -Path $Output -Force | Out-Null
    Copy-Item -LiteralPath 'target/lua53/release/cer.exe' -Destination (Join-Path $Output 'cer.exe')
    Copy-Item -LiteralPath 'target/lua54/release/cer.exe' -Destination (Join-Path $Output 'cer-lua54.exe')
    foreach ($name in @('cer-script-host.exe', 'cer-test-target.exe', 'cer_injected_host.dll')) {
        Copy-Item -LiteralPath "target/lua53/release/$name" -Destination (Join-Path $Output $name)
    }
    $notices=Join-Path $Output 'licenses'
    New-Item -ItemType Directory -Path $notices -Force | Out-Null
    Copy-Item -LiteralPath 'vendor/asmtk/LICENSE.md' -Destination (Join-Path $notices 'AsmTK-LICENSE.md')
    Copy-Item -LiteralPath 'vendor/asmjit/LICENSE.md' -Destination (Join-Path $notices 'AsmJit-LICENSE.md')
    Copy-Item -LiteralPath 'vendor/README.md' -Destination (Join-Path $notices 'assembler-provenance.md')
    foreach ($file in (Get-ChildItem -LiteralPath 'vendor/licenses' -File)) {
        Copy-Item -LiteralPath $file.FullName -Destination $notices -Force
    }
    foreach ($name in @('README.md', 'LICENSE')) {
        if (Test-Path -LiteralPath $name) { Copy-Item -LiteralPath $name -Destination $Output }
    }
    foreach ($directory in @('sdk', 'examples', 'docs')) {
        foreach ($file in (Get-ChildItem -LiteralPath $directory -Recurse -File)) {
            if ($file.Extension -in @('.pyc', '.pyo')) { continue }
            $relative = $file.FullName.Substring($packageRoot.Length + 1)
            $destination = Join-Path $Output $relative
            New-Item -ItemType Directory -Path (Split-Path -Parent $destination) -Force | Out-Null
            Copy-Item -LiteralPath $file.FullName -Destination $destination -Force
        }
    }
    $dllOutput = Join-Path $Output 'examples\dll\bin'
    New-Item -ItemType Directory -Path $dllOutput -Force | Out-Null
    foreach ($name in @('ordinary','cer-v1','cer-v2','cer-v3','regions','dependency','dependent','aa_fixture')) {
        Copy-Item -LiteralPath "target/phase4/dlls/$name.dll" -Destination $dllOutput -Force
    }
    if (-not $SkipRuntimeVerification) { foreach ($version in @('5.3', '5.4')) {
        $actual = & (Join-Path $Output 'cer.exe') --lua-version $version --json runtime | ConvertFrom-Json
        if ($LASTEXITCODE -ne 0 -or $actual.lua_version -ne $version) { throw "Backend verification failed: $version" }
    } }
    $workspaceText = Get-Content -LiteralPath 'Cargo.toml' -Raw
    $versionMatch = [regex]::Match($workspaceText, '(?s)\[workspace\.package\].*?version\s*=\s*"([^"]+)"')
    if (-not $versionMatch.Success) { throw 'Workspace version was not found' }
    [ordered]@{
        version=$versionMatch.Groups[1].Value; source_revision=(& git rev-parse HEAD)
        backends=@('lua53','lua54'); controller_architecture='x64'
        run_id=$env:GITHUB_RUN_ID; run_attempt=$env:GITHUB_RUN_ATTEMPT
    } | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $Output 'manifest.json') -Encoding utf8
    Write-Host "Package: $Output"
} finally {
    Pop-Location
}
