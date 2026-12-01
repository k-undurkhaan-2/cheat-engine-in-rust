# Phase 4 runtime checks in GitHub Actions

The `Windows` workflow in `.github/workflows/windows.yml` runs on pushes and
pull requests, with a manual `workflow_dispatch` entry point. Runtime checks use
fresh GitHub-hosted `windows-latest` x64 runners. The operator's workstation is
used only for editing, static checks, unit tests and builds. CI uses the pinned
Rust 1.100.1 toolchain, the lockfile, bundled static libffi, and MSVC-built sample
DLLs. It does not use a self-hosted runner or Daybreak.

## Checks and artifacts

| Check | Required behavior | Evidence artifact |
| --- | --- | --- |
| Build, lint and DLL runtime (`lua53`, `lua54`) | Existing format/Clippy/workspace tests and x86 fixture build; explicitly run all four ignored `dll_e2e` tests serially | `phase4-dll-lua53`, `phase4-dll-lua54`: complete test output and JSON verdict with revision/run/attempt |
| Build controlled x64 probe | Compile the standalone example, owned x64 target and C++ probe once | `phase4-probe-binaries`: inputs reused by the five scenario jobs |
| Controlled x64 probe (`success`) | Matching execution PID, value 123456 → 654321, status zero, DLL absent after unload, two allocations released, three remote threads completed, target responds after unload and is reaped | `phase4-probe-success`: native JSON and stderr |
| Controlled x64 probe (`load-failure`, `missing-export`, `target-exit`, `timeout`) | Expected failure message and nonzero native exit, followed by confirmed target reaping; unknown failures fail CI | One `phase4-probe-<scenario>` JSON/stderr artifact per case |
| Package and compiler-free runtime | Both release backends, static PE/import/export checks, C calls and adjacent dependency, CER V1–V3 in both hosts with compiler discovery disabled, existing dispatcher/console checks | `phase4-package-evidence`: static and runtime JSON; `cer-windows-x64`: verified distribution |

The DLL suite covers integer/floating-point register and stack arguments, exact
integer boundaries, special floats, strings/null/buffers, nonzero C returns as
data, V1–V3 with x64/x86 targets, startup/REPL/batch/jobs, crashes/timeouts,
in-process delayed cancellation, repeated unloading and Unicode/space paths.
It remains ignored in an ordinary `cargo test`; CI opts in explicitly and
rejects a zero-test run. Schema/range/PE rejection is also covered by unit tests.

Each probe scenario runs in a separate runner and only operates on the fixture
it starts. Expected negative native exits become successful CI checks only
after JSON and process-exit assertions pass. They are not blanket
`continue-on-error` steps. The existing prototype owns timeout/failure cleanup;
runner teardown is an additional bound if a test hangs. All jobs and runtime
steps have time limits, matrix fail-fast is disabled, and evidence upload uses
`always()` so available failure evidence is retained.

The package job waits for both the DLL and probe matrices. A failed runtime
check prevents publication of a verified distribution. GitHub artifact metadata
binds every report to the workflow run and source revision. Reports are actual
outputs, not checked-in sample success files.

## Running and interpreting the workflow

Push a commit without a skip-CI marker to `codex/phase-4-dll-and-injection`, or
re-run an existing run from GitHub Actions. The manual dispatch entry point is
available once GitHub has registered a dispatchable version of the workflow on
the default branch. The original feature commit deliberately used `[skip ci]`
before hosted runtime validation was requested; the CI follow-up does not.

The same commands can reproduce individual checks on an explicitly authorized
Windows lab host:

```powershell
./scripts/verify-phase4.ps1 -Backend lua53
./scripts/verify-phase4.ps1 -Backend lua54
./scripts/run-injection-prototype.ps1 -Scenario success
./scripts/run-injection-prototype.ps1 -Scenario timeout
```

Compiler-free validation hides compilers from `PATH` and disables the compiler
discovery root in CLI child processes after building the fixtures. The runner
still has build tools installed; this establishes that precompiled execution
does not need to discover a compiler, not that the VM lacks one. Windows and
the compatible VC++ runtime remain prerequisites.

A green run is evidence for its runner image and exact commit. It does not
establish support for arbitrary target processes or a general CER injected
mode. The [initial local validation record](phase4-validation.md) remains a
separate historical record. Runtime results must be read from the linked CI run
and its artifacts; workflow configuration alone is not acceptance evidence.
