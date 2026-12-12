# cheat-engine-in-rust

A Windows user-mode process memory engine written in Rust, with a 64-bit CLI for
x86 and x64 targets. It provides typed memory scans and rescans, reads and writes,
freezes, Cheat Table hierarchy and batch editing, persistent pointer maps, and
cross-session pointer rescans. Multi-frame snapshots capture exact-result pools,
candidate windows or complete memory ranges, with offline Rust/Python readers
for verification, export and comparison.

One distribution includes vendored Lua 5.3.6 and 5.4.9, selected once at startup;
the default remains 5.3. C++17 scripts and precompiled CER/ordinary C DLLs support
isolated, in-process and native x64 injected execution, including persistent DLL
sessions. The documented x86/x64 Auto Assembler subset supports mixed Lua/ASM
and shares activation, cleanup and recovery with Cheat Tables.

See [Phase 7 Auto Assembler compatibility](docs/phase7.md),
[phase 6 region metadata](docs/phase6.md),
[DLL/AA usage and recovery](docs/phase5.md), the
[AA compatibility list](docs/aa-compatibility.md), and the
[recorded acceptance results](#release-validation).

## Version 0.7.1 draft preparation

`0.7.1` adds target architecture blocks, packed structure definitions, inline Lua
calls and binary dependency snapshots for x86/x64. Native x64 targets also gain
tracked DLL loading, asynchronous workers and ordered thread wait barriers.
CLI, Lua and Cheat Tables use the same execution and recovery paths.

`aa check` / `autoAssembleCheck` execute Lua and load requested DLLs; they do
not write planned patches or start AA worker threads. Loaded DLLs remain in the
target for its lifetime. `aa executions`, `aa wait <id> [--timeout-ms N]` and
`aa libraries` expose operation state, including failed and interrupted waits.
DISABLE runs its saved stop logic once, waits up to five seconds, and retains
unfinished recovery resources. Session cleanup sends all stop actions before
waiting. See [0.7.1 release notes](docs/releases/0.7.1.md),
[the full lifecycle contract](docs/phase7.md) and
[the complete examples](examples/aa/phase7/v0.7.1/compatibility.ct).

This delivery ends at a draft PR. It does not create a tag or publish a release.

## Retained 0.7.0 baseline

`0.7.0` extends the 0.6.2 baseline with shared AA allocations, instruction
reassembly, alignment and static includes. CLI, Lua and CT activation share the
implementation, saved include snapshots and recovery rules. Managed global names
remain reserved after their symbols are hidden, preventing local labels from
shadowing shared allocations. New examples, nested include fragments and
iced-x86 notices ship in the portable package. See the
[0.7.0 release notes and publication checklist](docs/releases/0.7.0.md) and
[Phase 7 usage](docs/phase7.md).

The release retains the Phase 1–6 feature set, including:

- **Snapshot V3 region metadata:** full intersecting region boundaries, raw
  Win32 memory attributes and explicit field validity. Fixed captures refresh
  metadata each frame; region query gaps and unreadable sample bytes are reported
  separately. Existing V1/V2 snapshots remain readable and appendable.
- **Read-only region queries:** `regions-query` through the existing CER V3
  callback and the C++ `cer::query_regions` helper, plus Rust/Python per-window
  region lookups and exports. CER ABI V1-V3 layouts and CallSpec V1 stay compatible.
- **Snapshot reader fixes:** consistent Rust/Python handling of unresolved WOW64
  windows and cancellation checks while skipping unresolved capture selections,
  with regression coverage for adjacent allocations and target exit.
- **Injected-host load diagnostics:** failures identify the target PID, host DLL
  path and process signature policy, and explain why the requested DLL entry's
  logs or status files may be absent. See
  [injected host load failures](docs/phase5.md#injected-host-load-failures).

The portable package includes both Lua runtimes, both native hosts, the controlled
test target, SDK, precompiled DLL examples (including `regions.dll`), Lua/CT/AA
and Python examples, and documentation. Extract the whole package and keep
`cer.exe`, `cer-lua54.exe`, `cer-script-host.exe` and `cer_injected_host.dll`
together.

The x64 controller supports x86 and x64 memory targets and the documented AA
subset; target-resident DLL execution requires native x64. This candidate does
not include an x86 controller or injected host. See [scope](#scope) for the
remaining compatibility limits.

Windows 10/11 x64 are the intended desktop platforms. The recorded hosted
acceptance used Windows Server 2025; it is not a separate clean-install test of
each desktop OS. Precompiled DLL calls and AA require no external compiler;
`cpp` source compilation requires the Build Tools, and the packaged executables
require the x64 Visual C++ v14 runtime. The Python snapshot tools require Python
3.11 or newer.

The merged `0.7.0` implementation passed
[master Windows acceptance](https://github.com/k-undurkhaan-2/cheat-engine-in-rust/actions/runs/48064197114),
including both Lua backends, Phase 4–7 suites and compiler-free package/Ctrl+C
checks. The [validation below](#release-validation) and
[release record](docs/releases/0.7.0.md) identify the tested source, artifact
digest and publication requirements.
The planned portable asset is `cer-0.7.0-windows-x86_64-msvc.zip`, accompanied by
a validation archive, signed `SHA256SUMS` and the signing public key. Final
archives, a signed `v0.7.0` tag and publication remain pending. The retained
[CI distribution](https://github.com/k-undurkhaan-2/cheat-engine-in-rust/actions/runs/48064197114/artifacts/16168574657)
is an implementation-baseline build. Published downloads are listed on
[GitHub Releases](https://github.com/k-undurkhaan-2/cheat-engine-in-rust/releases).

## Build and verify

Requirements: Windows 10/11 x64 and Visual Studio 2022 C++ x64/x86 Build Tools with
a Windows SDK, C++20 support, and CMake >= 3.31. Rust is pinned in
`rust-toolchain.toml`. The optional bootstrap installs Rust under the ignored
`target/toolchain` directory without changing the global PATH.

Local verification is limited to static checks, unit/mock tests, builds and
static package inspection. Actual DLL loading, injection, AA patching and
generated-code execution run only on GitHub-hosted Windows CI. Use these local
commands; do not combine `lua53` and `lua54` or use `--all-features`:

```powershell
.\scripts\bootstrap.ps1
. .\scripts\env.ps1
cargo build --locked --workspace
cargo build --locked -p ce-cli --bin cer-test-target --target i686-pc-windows-msvc
cargo fmt --all -- --check
foreach ($backend in @('lua53', 'lua54')) {
    cargo test --locked --workspace --lib --bins --no-default-features --features "ce-cli/$backend,ce-lua/$backend"
    cargo clippy --locked --workspace --all-targets --no-default-features --features "ce-cli/$backend,ce-lua/$backend" -- -D warnings
}
# Build both backends into separate directories and assemble target/dist/cer.
.\scripts\package.ps1 -SkipRuntimeVerification
python scripts/verify_package.py --static-only
```

The [Windows workflow](.github/workflows/windows.yml) runs the full workspace
tests and explicit native acceptance suites for both Lua backends. The x86
fixture must be built before integration tests; `CER_X86_TARGET` can override its
path. A direct `cargo build --locked --workspace --release` produces `cer.exe`,
`cer-script-host.exe`, `cer-test-target.exe` and `cer_injected_host.dll` under
`target/release`. Keep both native hosts next to `cer.exe`. Running an existing
DLL or an AA script uses no compiler or external assembler; the CLI's `cpp`
command compiles source and requires the Build Tools.

Prebuilt executables require the x64 Visual C++ v14 runtime and Windows CRT
(`VCRUNTIME140.dll` is still an import). Build Tools are not required for
precompiled DLL calls or AA scripts; see
[runtime prerequisites](docs/dll-calls.md#loading-and-building-examples).

The dual-runtime package includes `cer.exe` (5.3), `cer-lua54.exe` (5.4),
`cer-script-host.exe`, `cer_injected_host.dll`, the controlled test target, SDK,
precompiled DLLs, AA/CT/Lua examples, documentation, the project MIT license and
AsmTK/AsmJit license notices. `cer --lua-version 5.4 --pid <PID>` chooses 5.4 before attaching.
`cer --json runtime` reports the active backend. Keep both Lua executables
together; a missing or mismatched companion is an explicit error.
See [phase 3 usage and contracts](docs/phase3.md) for scan, pointer and snapshot workflows.
Measured release comparisons and resource costs are recorded in the
[phase 3 performance report](docs/phase3-performance.md).

## Try the full workflow

The native execution examples below are also used as hosted CI fixture recipes;
follow the verification boundary above when reproducing their runtime checks.

Run `cer-test-target.exe` in one terminal. It prints JSON containing a PID, memory
addresses, a pointer-chain root, and the allocated range. Keep it running; its
stdin accepts `get`, `set <i32>`, `mutate`, and `exit`.

In another terminal, start `cer --pid <PID>`, then use the reported addresses:

```text
symbol fixture_value <VALUE_ADDRESS_IN_HEX>
scan i32 123456 --start <BASE_IN_HEX> --end <END_IN_HEX>
results --limit 20
write fixture_value i32 777 --verify
next --mode changed
read fixture_value i32
table add Value i32 fixture_value
table activate 1
wait
freezes
table deactivate 1
wait
table save 'example.CT'
table load 'example.CT'
lua 'examples/lua/read_write.lua'
wait
cpp 'examples/cpp/read_write.cpp' --mode inproc --profile release
wait
cpp 'examples/cpp/read_write.cpp' --mode isolated
wait
quit
```

You can also start `cer.exe` without arguments and attach at the `cer>` prompt
with `--pid <PID>` or `attach <PID>`. Commands at the prompt and in command files
accept an optional `cer` or `cer.exe` prefix, so `cer --help`, `--help`,
`cer scan --help`, and `cer --pid <PID> read <ADDRESS> i32` work there too.
Help and version requests keep the session open. Selecting a PID uses the same
attachment path as `attach`: it stops scripts, disables active AA/CT scripts,
unloads DLL sessions, stops freezes and clears the previous scan state before
connecting. Cleanup failure retains the existing session for recovery.
`--json` and `--commands` are startup options; pass them when launching the
executable. In JSON sessions, help and version responses use the `help` and
`version` fields instead of `error`.

Address expressions are hexadecimal by default; use `#12345` for decimal.
Supported forms include `module.exe+1234`, `"module name.exe"+20`, registered
symbols, and nested dereferences such as `[[module.exe+100]+20]+8`. CT pointer
offsets are interpreted in CE order (last XML offset first).

Interactive Lua, C++ and DLL load/invoke/run/call commands start background tasks.
Use `jobs`, `wait`, or `stop`; only one script task runs at a time. Lua globals
persist between successful script executions in an attached session. A new
process or table resets the Lua
runtime. Freezes last for the session; use interactive mode or a batch containing
`wait <milliseconds>` when freezing values.

For automation, use `cer --pid <PID> --json --commands workflow.txt`. Each
nonempty, non-comment line is a CLI command and produces one JSON result. Batch
scripts wait for completion unless `--background` is specified; a failure stops
the batch and returns exit code 1. Command files use shell-style quoting: quote
Windows paths with **single quotes** to preserve backslashes. Use `cer --help`,
`cer scan --help`, and `cer table --help` for the full syntax.

## Scans and scripts

- Numeric types: `u8/i8/u16/i16/u32/i32/u64/i64/f32/f64`. First-scan modes are
  `exact`, `range` (with `--upper`), `unknown`, `greater-than`, and `less-than`.
  Rescans additionally support `changed`, `unchanged`, `increased`, `decreased`,
  `increased-by`, and `decreased-by`.
- Strings: `utf8` and `utf16`; byte patterns: `bytes`, for example
  `scan bytes 'DE A? ?? EF'`. Strings and patterns use exact candidate rechecks.
- Scan filters include range, module, writable/executable status, Copy-on-Write,
  region kind, step alignment, and hexadecimal address suffix. Numeric alignment
  defaults to the type width; `--alignment 1` enables unaligned scanning.
  `--rounding native` is the default and supports absolute `--epsilon` tolerance;
  `rounded`, `extreme-rounded`, and `truncated` use the input's decimal precision
  and cannot be combined with a nonzero epsilon.
- Snapshots use compact offsets and sampled values for sparse results, and raw
  bytes plus candidate bitmaps for dense results. Empty blocks need no file.
  Each worker appends its blocks to one file to avoid many tiny files.
  The default is up to four workers and a 256 MiB scanner buffer budget. Results
  are paginated and do not allocate a vector containing every matching address.
- `sdk/cer.hpp` defines the versioned C++ ABI and typed helpers. All three DLL
  modes support CER V1-V3 without changing their layouts. The isolated host
  accesses the target through a duplicated process handle, avoiding per-read
  IPC. The injected host builds callbacks and argument storage inside the x64
  target; controller function pointers never cross the process boundary.

See [compatibility](docs/compatibility.md) for the exact CT/Lua subset and lifecycle
contracts, and [architecture](docs/architecture.md) for implementation details.
The [fixture CT](examples/tables/fixture.CT) demonstrates data entries and Lua
enable/disable behavior after registering `fixture_value` in the attached session.

See [snapshot usage](docs/snapshots.md), the [versioned format](docs/snapshot-format.md),
and [snapshot measurements](docs/snapshot-benchmark.md) for the phase-2 workflow.

[Phase 6](docs/phase6.md) adds full region boundaries, raw Win32 memory attributes
and explicit field validity to new V3 window snapshots, plus a read-only CER V3
`regions-query` operation. Fixed captures refresh metadata each frame; region
query gaps and unreadable sample bytes are reported separately. Rust/Python
readers retain V1/V2 reading and append compatibility.
Run `python scripts/verify_snapshot_python.py` with Python 3.11+ after the Rust
build to compare both readers against controlled x64/x86 targets.

## Performance baseline

Build release binaries, then run this native benchmark on a GitHub-hosted Windows
runner:

```powershell
. .\scripts\env.ps1
.\target\release\cer.exe benchmark --sizes 64,256,1024 --repeats 3 --output target/benchmarks/baseline.json
```

The benchmark writes JSON and CSV. Every sample uses a fresh scanner process and
a deterministic fixture. It measures exact, unknown, changed, and high-hit-rate
scans, plus isolated and inproc C++ execution with scalar and batched memory reads.
Compilation and execution timings are separate. See [benchmark methodology and
baseline](docs/benchmark.md). Relative performance against Cheat Engine is not
claimed by this release.

The [scan optimization measurements](docs/scan-optimization.md) include before
and after results for sparse exact-f32 scans, dense/rescan controls, source
revisions, and the complete raw reports.

For a focused exact-float measurement with one `100.0f` per 64 KiB, run
`.\scripts\measure-scans.ps1`. It records three repetitions at each standard size,
including executable SHA-256, source revision, resource counters, and scan phase
timings. Normal `scan`/`next` output also includes `worker_timings`: read, match,
and snapshot wall seconds summed across workers. These overlapping times help
locate a bottleneck and must not be added together as end-to-end or CPU time.

## DLL execution and persistent sessions

Run an existing CER V1-V3 script DLL against an attached target, or call a declared
ordinary C export without attaching when using isolated/inproc mode:

```powershell
cer --pid 1234 dll run .\script.dll --mode isolated
cer dll call .\ordinary.dll --entry add --spec .\examples\dll\specs\add.json
cer --pid 1234 dll run .\script.dll --mode injected
```

`dll run`, `dll call` and `cpp` accept `--mode isolated|inproc|injected`,
`--timeout-ms` (default 30000), and `--background`, with REPL, command-file, JSON
and job-control support. The default mode remains isolated; injected execution
requires an attached native x64 target. The one-shot commands unload after the
call completes, retaining ownership if an injected call is still pending. C calls
cover integers, floats, UTF-8/UTF-16, null pointers and byte buffers from a strict
versioned JSON CallSpec V1. CER ABI V1-V3 and CallSpec V1 remain compatible.

Use a REPL or command-file session to retain a module across calls. In this REPL
example, replace `<MODULE_ID>` with the ID reported after the load's `wait`:

```text
dll inspect examples/dll/bin/ordinary.dll
dll load examples/dll/bin/ordinary.dll --mode isolated
wait
dll invoke <MODULE_ID> --entry counter --spec examples/dll/specs/counter.json
wait
dll invoke <MODULE_ID> --entry counter --spec examples/dll/specs/counter.json
wait
dll list
dll unload <MODULE_ID>
```

The counter returns 1, then 2; unloading and reloading resets it. `dll inspect`
reads PE architecture, imports, exports and CER entry presence without loading
the DLL. Use `dll invoke <MODULE_ID> --cer` for a CER entry; `--cer` is exclusive
with `--entry`/`--spec`. Each isolated module owns a child host, inproc modules
remain in the controller, and injected modules remain in the target host.

| Mode | Timeout/cancellation and cleanup |
| --- | --- |
| `isolated` | Terminate and reap the module's child host; retain bounded call logs and failure diagnostics. |
| `inproc` | Request cooperative cancellation and retain call storage and the library until return. |
| `injected` | Request cooperative cancellation and retain the pending request; use `dll list` and `dll wait <MODULE_ID>` to observe completion without replaying it. |

Busy modules cannot be unloaded. For pending injected calls, `dll list` preserves
errors and completed results, reporting `result_available` until the result is
collected. Injected CER logs use the session protocol without redirecting target
stdout/stderr. A controller disconnect requests cancellation and cleanup after the worker returns;
cleanup never terminates the user's target. See [DLL usage](docs/dll-calls.md) and
[phase 5 recovery](docs/phase5.md#timeouts-and-recovery).

## Auto Assembler and CT lifecycle

The independent `ce-aa` engine supports x86/x64 targets using pinned, statically
embedded AsmTK and AsmJit. Its CE subset includes enable/disable sections, defines,
forward labels, near allocations, symbols, assertions, AOB scans, raw memory
copying, page protection and data directives, plus Intel instructions including
x87 and SSE/SSE2. The [compatibility list](docs/aa-compatibility.md) specifies
supported syntax, numeric rules, limits and unsupported controls.

For the hosted `cer-test-target --aa-fixture` example, attach to its reported PID
and register its `code` and `value` addresses. Use the activation ID returned by
`aa enable`:

```text
symbol fixture_code <CODE_ADDRESS_IN_HEX>
symbol fixture_value <VALUE_ADDRESS_IN_HEX>
aa check examples/aa/code-cave.cea
aa enable examples/aa/code-cave.cea
aa list
aa disable <ACTIVATION_ID>
```

`aa enable` requires a REPL or command-file session; command-file completion
cleans up its activations. For a standalone script, use
`cer --pid <PID> aa run script.cea` to keep the activation alive until Ctrl+C or
target exit, then disable it. Lua `autoAssemble` and `autoAssembleCheck`, CT
`Active`, table commands and MemoryRecord APIs share the same coordinator.
`{$lua}` / `{$asm}` blocks and Lua
returning assembly text are supported; see the [mixed Lua](examples/aa/mixed.lua)
and [mixed CT](examples/aa/mixed.ct) examples.

Checks set `syntaxcheck=true` while executing Lua blocks and may temporarily
allocate target memory. They are not side-effect-free, and arbitrary Lua effects
are not rolled back. `targetself=true` is unsupported. CT import itself executes
neither Lua nor AA, and activation handles are session-bound and never serialized
to CT XML.

Normal exit, target switch and table replacement send every activation's saved
stop action before waiting and releasing AA resources. DLLs loaded by AA remain
in the target; explicitly managed DLL sessions retain their own lifecycle rules. Editing or deleting an active script first disables
its saved version. Rollback checks bytes and protections before restoring them;
multi-address writes are not atomic. Failed restoration, instruction-cache flush
or resource release retains recovery state for `aa list` / `aa disable <ID>` and
prevents silently discarding the session. See the
[ownership and failure contract](docs/phase5.md#ownership-and-failure-behavior).

## Release validation

The v0.7.1 suites read the workspace version and bind runtime evidence to the
checked-out source SHA, backend, architecture and CI run/attempt. The expected
hosted test names live in [the acceptance manifest](scripts/phase7-tests.json).
The v0.7.1 implementation at
[`9938d63`](https://github.com/k-undurkhaan-2/cheat-engine-in-rust/commit/9938d630a319e7afb7e3b5790d67195ace24a583)
passed [Windows run 48966649632](https://github.com/k-undurkhaan-2/cheat-engine-in-rust/actions/runs/48966649632):
200 workspace tests and 30 separate native acceptance tests per Lua backend,
including 70 AA unit/mock tests, 21 Lua AA regressions and 14 hosted Phase 7
cases. Formatting, Clippy, x86 fixture builds, x64 release builds, all five
controlled probe scenarios and the dual-runtime compiler-free package also passed. See
[the release notes](docs/releases/0.7.1.md) and
[the source-bound evidence index](docs/releases/0.7.1-validation.json).
The following results are retained historical evidence for v0.7.0.

The merged `0.7.0` implementation at
[`8e3e205`](https://github.com/k-undurkhaan-2/cheat-engine-in-rust/commit/8e3e205c498193cc2b873016e5cedb9dbdbb92f8)
passed [master CI run 48064197114](https://github.com/k-undurkhaan-2/cheat-engine-in-rust/actions/runs/48064197114)
on December 8, 2026, using GitHub-hosted Windows Server 2025.
[PR #11 CI run 48036161604](https://github.com/k-undurkhaan-2/cheat-engine-in-rust/actions/runs/48036161604)
also passed, including the scan comparison. Its tested merge commit
[`aaf4403`](https://github.com/k-undurkhaan-2/cheat-engine-in-rust/commit/aaf440354123d4c349657eb7d31c42ad9877162a)
has the same source tree as `8e3e205`
(`c92d7fc6974e49f58dad9ff91c24eda5205ccdfe`).
Both runs include the managed-global label collision fix. Checks for subsequent
revisions are available in the
[Windows workflow](https://github.com/k-undurkhaan-2/cheat-engine-in-rust/actions/workflows/windows.yml).

| Acceptance group | Recorded result |
| --- | --- |
| Workspace tests | 157 passed per Lua backend; 21 native tests run separately below. Formatting, Clippy and release builds also passed. |
| Phase 4 DLL regression | 4 passed per backend. |
| Phase 5 native acceptance | 8 passed per backend, including persistent DLL state, x64 injected CER/C calls, cancellation/disconnect handling, executed x86/x64 code caves, mixed Lua/ASM, CT activation and CLI cleanup. |
| Phase 6 region metadata | 4 passed per backend, covering x64/WOW64 fixed and rediscovered captures through protection changes, decommit and release; isolated/inproc region queries for both target widths and injected queries for x64. |
| Phase 7 AA compatibility | 5 passed per backend, covering x86/x64 reassembly, shared allocations, alignment, include origins and saved dependencies, Lua/CT activation and cleanup. |
| Rust/Python snapshot readers | 12 capture combinations and 24 frames compared per backend across x64/x86; 5 offline region-metadata validation tests also passed per backend. |
| Controlled x64 probe | All 5 success/failure/timeout/target-exit scenarios passed. |
| CI distribution | Static package inspection and dual Lua, compiler-free DLL/AA execution, all three DLL modes, CER V1-V3, adjacent dependencies, paths with spaces, stdio/cwd/exit, Ctrl+C and companion validation passed. Phase 7 checks include extracted nested includes from another working directory, global pool cleanup and AA Ctrl+C cleanup. |
| Scan comparison | 15 scenario/size cells; no latest elapsed or matching-phase flags above 10% against the retained scan baseline. |

Both runs produced `phase4-dll-*`, `phase5-runtime-*`, `phase6-runtime-*`,
`phase7-runtime-*`, `phase4-probe-*` and `phase4-package-evidence` artifacts, plus the tested
`cer-windows-x64` distribution. The PR run also produced `phase3-benchmarks` with
environment details and raw JSON/CSV samples. Native acceptance logs and JSON
bind results to the checkout SHA, run ID, backend and expected test count. These
results describe those CI builds. The downloaded master artifact's SHA-256,
all 141 extracted files and 38 required-file/PE checks were verified locally;
the downloaded executables were not run locally. The
[evidence index](docs/releases/0.7.0-validation.json) records the immutable build
and artifact identities. Final download archives require their own packaging,
manifest and signature verification. See the
[publication checklist](docs/releases/0.7.0.md#publication-checklist),
[phase 5 reproduction and evidence](docs/phase5.md#reproduction-and-evidence),
[phase 6 verification](docs/phase6.md#verification) and
[Phase 7 verification](docs/phase7.md#examples-and-verification) for the hosted scripts.
The phase 4 injection prototype remains a controlled regression fixture alongside
the production x64 injected mode.

## Scope

The current scope excludes GUI functionality, Linux, full CE Auto Assembler
compatibility, x86 injection hosts, debugger/driver features and CER ABI V4.
AA C blocks, general conditional preprocessing and debugger controls
are explicitly unsupported. Native x64 target execution and the documented
x86/x64 AA subset are implemented.

## License

Project-owned code is licensed under the [MIT License](LICENSE).
Third-party components retain their own licenses. The vendored assembler
revisions and license locations are listed in the
[assembler provenance](https://github.com/k-undurkhaan-2/cheat-engine-in-rust/blob/master/vendor/README.md).
Portable packages include AsmTK, AsmJit, iced-x86 and its dependency notices under
`licenses/`.
