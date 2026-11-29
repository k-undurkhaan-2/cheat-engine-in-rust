$ErrorActionPreference = 'Stop'
$repoRoot = Split-Path -Parent $PSScriptRoot
$bootstrapDir = Join-Path $repoRoot 'target\bootstrap'
New-Item -ItemType Directory -Force $bootstrapDir | Out-Null
$installer = Join-Path $bootstrapDir 'rustup-init.exe'
Invoke-WebRequest 'https://static.rust-lang.org/rustup/dist/x86_64-pc-windows-msvc/rustup-init.exe' -OutFile $installer
$env:CARGO_HOME = Join-Path $repoRoot 'target\toolchain\cargo'
$env:RUSTUP_HOME = Join-Path $repoRoot 'target\toolchain\rustup'
& $installer -y --no-modify-path --profile minimal --default-toolchain 1.100.1-x86_64-pc-windows-msvc --component rustfmt,clippy --target i686-pc-windows-msvc
if ($LASTEXITCODE -ne 0) { throw 'Rust installation failed' }
. (Join-Path $PSScriptRoot 'env.ps1')
cargo --version
