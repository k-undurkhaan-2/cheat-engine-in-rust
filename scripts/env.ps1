$ErrorActionPreference = 'Stop'
$repoRoot = Split-Path -Parent $PSScriptRoot
$localCargo = Join-Path $repoRoot 'target\toolchain\cargo'
if (Test-Path (Join-Path $localCargo 'bin\cargo.exe')) {
    $env:CARGO_HOME = $localCargo
    $env:RUSTUP_HOME = Join-Path $repoRoot 'target\toolchain\rustup'
    $env:PATH = (Join-Path $localCargo 'bin') + ';' + $env:PATH
}
