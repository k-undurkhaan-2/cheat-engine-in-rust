# cheat-engine-in-rust

A Windows user-mode process memory engine written in Rust. Phase 1 provides a
64-bit CLI, memory scanning and writing, Cheat Table data support, Lua 5.3, and
C++17 scripts that run either in the tool or in an isolated host process.
Phase 2 adds persistent exact-result pools, candidate windows and complete memory
ranges, each with fixed or rediscovered multi-frame sampling. CLI, Lua and C++ V2
share the collector; offline Rust/Python readers verify, export and compare data.
Phase 3 adds threshold/delta scans, explicit CE float rounding, raw result pages,
V2 snapshots with V1 reading, persistent pointer maps and cross-session rescans,
CT hierarchy/batch editing, and native ABI V3. One distribution includes vendored
Lua 5.3.6 and 5.4.9, selected once at startup; the default remains 5.3.
Phase 4 adds precompiled CER and ordinary C DLL calls. Phase 5 adds persistent
DLL sessions, native x64 target execution, and x86/x64 Auto Assembler with mixed
Lua/ASM and shared CT lifecycle management. See [phase 5 usage and recovery](docs/phase5.md)
and the [AA compatibility list](docs/aa-compatibility.md).

## Build and verify

Requirements: Windows 10/11 x64 and Visual Studio 2022 C++ x64/x86 Build Tools with
a Windows SDK, C++20 support, and CMake >= 3.31. Rust is pinned in `rust-toolchain.toml`. The optional bootstrap
installs Rust under the ignored `target/toolchain` directory without changing the
global PATH:

```powershell
.\scripts\bootstrap.ps1
. .\scripts\env.ps1
cargo build --locked --workspace
cargo build --locked -p ce-cli --bin cer-test-target --target i686-pc-windows-msvc
cargo test --locked --workspace
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo build --locked --workspace --release
# Build both backends into separate directories and assemble target/dist/cer.
.\scripts\package.ps1
python scripts/verify_package.py
# Test the alternative backend. Do not combine lua53 and lua54 / --all-features.
cargo test --locked --workspace --no-default-features --features ce-cli/lua54,ce-lua/lua54
```

The x86 fixture must be built before integration tests. `CER_X86_TARGET` can
override its path. Release artifacts are `target/release/cer.exe`,
`cer-script-host.exe`, and `cer-test-target.exe`; keep the script host next to
`cer.exe`. Running an existing C++ DLL uses no compiler, but the CLI's `cpp`
command compiles source and therefore requires the Build Tools.

Prebuilt executables require the x64 Visual C++ v14 runtime and Windows CRT
(`VCRUNTIME140.dll` is still an import). Build Tools are not required to execute
`dll run`/`dll call`; see [runtime prerequisites](docs/dll-calls.md#loading-and-building-examples).

The dual-runtime package includes `cer.exe` (5.3), `cer-lua54.exe` (5.4), the C++
host, SDK, examples and documentation. `cer --lua-version 5.4 --pid <PID>` chooses
5.4 before attaching. `cer --json runtime` reports the active backend. Keep both
executables together; a missing or mismatched companion is an explicit error.
See [phase 3 usage and contracts](docs/phase3.md) for the complete workflows.
Measured release comparisons and resource costs are recorded in the
[phase 3 performance report](docs/phase3-performance.md).

## Try the full workflow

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
attachment path as `attach`: it stops existing freezes and scripts and clears
the previous scan state before connecting. `--json` and `--commands` are startup
options; pass them when launching the executable. In JSON sessions, help and
version responses use the `help` and `version` fields instead of `error`.

Address expressions are hexadecimal by default; use `#12345` for decimal.
Supported forms include `module.exe+1234`, `"module name.exe"+20`, registered
symbols, and nested dereferences such as `[[module.exe+100]+20]+8`. CT pointer
offsets are interpreted in CE order (last XML offset first).

Interactive script commands start background tasks. Use `jobs`, `wait`, or
`stop`; only one script task runs at a time. Lua globals persist between successful
script executions in an attached session. A new process or table resets the Lua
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
- `sdk/cer.hpp` defines the versioned C++ ABI and typed helpers. Both modes load
  the same DLL and call the same entry point. The isolated host accesses the
  target through a duplicated process handle, avoiding per-read IPC.

See [compatibility](docs/compatibility.md) for the exact CT/Lua subset and lifecycle
contracts, and [architecture](docs/architecture.md) for implementation details.
The [fixture CT](examples/tables/fixture.CT) demonstrates data entries and Lua
enable/disable behavior after registering `fixture_value` in the attached session.

See [snapshot usage](docs/snapshots.md), the [versioned format](docs/snapshot-format.md),
and [snapshot measurements](docs/snapshot-benchmark.md) for the phase-2 workflow.
Run `python scripts/verify_snapshot_python.py` with Python 3.11+ after the Rust
build to compare both readers against controlled x64/x86 targets.

## Performance baseline

Build release binaries, then run:

```powershell
. .\scripts\env.ps1
.\target\release\cer.exe benchmark --sizes 64,256,1024 --repeats 3 --output target/benchmarks/baseline.json
```

The benchmark writes JSON and CSV. Every sample uses a fresh scanner process and
a deterministic fixture. It measures exact, unknown, changed, and high-hit-rate
scans, plus both native execution modes with scalar and batched memory reads.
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

The current scope excludes GUI functionality, Linux, full Auto Assembler, debugger/driver
features, and code execution inside the target process.
## Precompiled DLL support (phase 4)

Run an existing CER V1–V3 script DLL, or call a declared ordinary C export without
attaching a target:

```powershell
cer --pid 1234 dll run .\script.dll --mode isolated
cer dll call .\ordinary.dll --entry add --spec .\examples\dll\specs\add.json
```

Both accept `--mode isolated|inproc`, `--timeout-ms` (default 30000), and
`--background`, with REPL, command-file, JSON and job-control support. C calls
cover integers, floats, UTF-8/UTF-16, null pointers and byte buffers from a strict
versioned JSON spec. DLL execution needs no compiler. `cpp` continues to compile
source. See [DLL usage](docs/dll-calls.md) and the [phase 4 design and validation
boundary](docs/phase4.md). Release packages include precompiled demonstration DLLs.

The x64 injection prototype is an independent Cargo example with an owned test
target; it does not add a general injected mode. The Windows GitHub Actions
workflow runs the DLL acceptance suite for both Lua backends, five controlled
probe scenarios, and compiler-free release-package calls. Runtime checks run on
GitHub-hosted Windows runners; local checks remain limited to static analysis,
unit tests and builds. See [CI checks and evidence](docs/phase4-ci.md).
