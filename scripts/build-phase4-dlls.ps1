param([string]$Output = "$PSScriptRoot\..\target\phase4\dlls")
$ErrorActionPreference = 'Stop'
$sourceRoot = Join-Path (Split-Path -Parent $PSScriptRoot) 'examples\dll'
$vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
$installation = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
if ($LASTEXITCODE -ne 0 -or -not $installation) { throw 'MSVC x64 build tools are required to build examples' }
# This command imports the discovered developer environment only. User paths are
# passed to cl.exe as individual arguments, never interpolated into cmd.exe.
$vcvars = Join-Path $installation 'VC\Auxiliary\Build\vcvars64.bat'
if ($vcvars.IndexOfAny([char[]]'"%') -ge 0 -or $vcvars.Contains("`n") -or $vcvars.Contains("`r")) { throw 'Unsupported MSVC path' }
$startup = [System.Diagnostics.ProcessStartInfo]::new()
$startup.FileName = 'cmd.exe'
$startup.Arguments = '/d /s /c ""{0}" >nul && set"' -f $vcvars
$startup.UseShellExecute = $false
$startup.CreateNoWindow = $true
$startup.RedirectStandardOutput = $true
$startup.RedirectStandardError = $true
$process = [System.Diagnostics.Process]::Start($startup)
$stderr = $process.StandardError.ReadToEndAsync()
$environment = $process.StandardOutput.ReadToEnd() -split "`r?`n"
$process.WaitForExit()
$environmentCode = $process.ExitCode
$environmentError = $stderr.GetAwaiter().GetResult()
$process.Dispose()
if ($environmentCode -ne 0) { throw "MSVC environment initialization failed: $environmentError" }
$saved = @{}
try {
    foreach ($line in $environment) {
        if ($line -match '^([^=]+)=(.*)$') {
            $name = $Matches[1]
            if ($name -notin @('PATH','INCLUDE','LIB','LIBPATH','VCToolsInstallDir')) { continue }
            # Some launchers inherit both Path and PATH. Keep the first entry
            # emitted by vcvars instead of overwriting it with a duplicate.
            if ($saved.ContainsKey($name)) { continue }
            $saved[$name] = [Environment]::GetEnvironmentVariable($name, 'Process')
            [Environment]::SetEnvironmentVariable($name, $Matches[2], 'Process')
        }
    }
    New-Item -ItemType Directory -Path $Output -Force | Out-Null
    $destination = (Resolve-Path -LiteralPath $Output).Path
    Push-Location $destination
    try {
        $compiler = Join-Path $env:VCToolsInstallDir 'bin\Hostx64\x64\cl.exe'
        function Build-Dll([string]$Name, [string]$Source, [string[]]$Extra = @()) {
            & $compiler /nologo /LD /std:c++17 /EHsc /W4 /WX /O2 /MT /utf-8 (Join-Path $sourceRoot $Source) "/Fo$Name.obj" "/Fe$Name.dll" @Extra /link /INCREMENTAL:NO
            if ($LASTEXITCODE -ne 0) { throw "DLL build failed: $Name" }
        }
        Build-Dll ordinary ordinary.cpp
        foreach ($version in @(1, 2, 3, 99)) { Build-Dll "cer-v$version" cer.cpp @("/DCER_TEST_ABI=$version") }
        Build-Dll cer-fail cer_fail.cpp
        Build-Dll cer-wait cer_wait.cpp
        Build-Dll cer-log cer_log.cpp
        Build-Dll regions regions.cpp
        Build-Dll probe probe.cpp
        Build-Dll aa_fixture aa_fixture.cpp
        Build-Dll aa_slow aa_fixture.cpp @('/DAA_LOAD_DELAY=1500')
        Build-Dll aa_timeout aa_fixture.cpp @('/DAA_LOAD_DELAY=35000')
        Build-Dll dependency dependency.cpp
        Build-Dll dependent dependent.cpp @('dependency.lib')
    } finally { Pop-Location }
} finally {
    foreach ($entry in $saved.GetEnumerator()) { [Environment]::SetEnvironmentVariable($entry.Key, $entry.Value, 'Process') }
}
Write-Host "Precompiled examples: $destination"
