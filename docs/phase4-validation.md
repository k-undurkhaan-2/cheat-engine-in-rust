# Phase 4 delivery verification — 2026-12-01

This record covers the initial implementation and its explicitly reduced local
validation scope. Local DLL/fixture/injection acceptance was cancelled by the
operator. The subsequent [GitHub CI follow-up](phase4-ci.md) runs those checks on
hosted Windows runners and records its evidence separately; it does not relabel
the local results below as runtime validation. No Daybreak model, service or
output was used.

## Executed checks

| Check | Observed result |
| --- | --- |
| `cargo fmt --all -- --check` and `git diff --check` | Passed |
| Workspace Clippy, all targets, Lua 5.3 and Lua 5.4, `-D warnings` | Both passed |
| Workspace library/binary unit tests, Lua 5.3 | 19 passed, 0 failed |
| Workspace library/binary unit tests, Lua 5.4 | 19 passed, 0 failed |
| `cargo test --locked -p ce-core` | 50 passed: 5 library, 24 core, 4 pointer, 17 snapshot tests |
| `cargo test --locked -p ce-native --example inject_probe` | 2 passed: synthetic target export forwarders and fixed protocol layout/wire encoding |
| x86 fixture build | Passed; resulting PE machine inspected as `0x014c` |
| `cargo build --locked -p ce-native --example inject_probe` | Passed; executable built, not run |
| `cargo test --locked -p ce-cli --test dll_e2e --no-run` | Passed; the four opt-in runtime tests were compiled/linked, not executed |
| MSVC example DLL build | All 11 DLLs compiled with `/W4 /WX`; none loaded |
| Workspace release builds, Lua 5.3 and Lua 5.4 | Both passed |
| PowerShell script parsing and Python verifier syntax | Passed |
| Package assembly with `-SkipRuntimeVerification` | Passed |
| Package static verifier | Passed: 15 required files, 10 AMD64 PE images, expected DLL export names, import tables and SHA-256 hashes |

The workspace unit totals overlap the core library tests; they are per-command
counts, not a sum of unique tests. Existing Lua unit tests operate on their own
test process. The fixture binary's unit harness has zero tests and does not run
the fixture main function. Core integration tests use mock memory/disk fixtures.
The probe's two tests operate on synthetic PE bytes and wire bytes, with no
remote process, DLL load or injection.

The native unit suite checks integer boundaries and decimal/hex semantics,
floating-point special values/overflow, strict null/string/buffer schemas,
version/count/file/aggregate limits, PE/header/architecture rejection without
loading, delayed completion after cancellation, bootstrap separation, and
lossless typed result serialization. CLI unit tests cover parsing, targetless
jobs, cancellation, logs and errors.

Executed commands (the build commands produce artifacts but do not execute DLLs):

```powershell
cargo fmt --all -- --check
git diff --check
# Each backend was selected independently; mutually exclusive Lua features were not combined.
cargo clippy --locked --workspace --all-targets --no-default-features --features ce-cli/lua53,ce-lua/lua53 -- -D warnings
cargo clippy --locked --workspace --all-targets --no-default-features --features ce-cli/lua54,ce-lua/lua54 -- -D warnings
cargo test --locked --workspace --lib --bins --no-default-features --features ce-cli/lua53,ce-lua/lua53
cargo test --locked --workspace --lib --bins --no-default-features --features ce-cli/lua54,ce-lua/lua54
cargo test --locked -p ce-core
cargo test --locked -p ce-native --example inject_probe
cargo build --locked -p ce-cli --bin cer-test-target --target i686-pc-windows-msvc
cargo build --locked -p ce-native --example inject_probe
cargo test --locked -p ce-cli --test dll_e2e --no-run
./scripts/build-phase4-dlls.ps1
./scripts/package.ps1 -SkipRuntimeVerification
python scripts/verify_package.py --static-only
```

Local output paths:

- `target/dist/cer/`: dual-runtime distribution, SDK, sources/specs, and six
  precompiled demonstration DLLs under `examples/dll/bin`.
- `target/phase4/dlls/`: all eleven C++ fixtures, including negative CER fixtures
  and the probe.
- `target/debug/examples/inject_probe.exe`: standalone laboratory executable.
- `target/phase4/package-static.json`: actual static package report, with
  `runtime_executed: false`, file sizes, hashes, imports and DLL export names.
  A copy is included as `package-static.json` in the distribution.
- `target/dist/cer-phase4-windows-x64.zip`: archive of the assembled distribution.

The local build used Rust/Cargo 1.100.1, MSVC x64 tools 14.44.35207,
`libffi` 5.3.0 and the locked `libffi-sys` 4.2.4 bundled static build.

The import inspection found **no external libffi DLL dependency**. It did find
`VCRUNTIME140.dll` and Windows CRT imports in the Rust executables. A compiler-free
machine still needs the compatible x64 VC++ runtime; see
[runtime prerequisites](dll-calls.md#loading-and-building-examples). Demonstration
DLLs use a static CRT; the dependent example imports its adjacent `dependency.dll`.

## Runtime acceptance deferred at initial delivery

No phase-4 runtime success evidence is claimed for the following:

- Loading/calling CER V1–V3 or ordinary C DLLs, including both hosts and x64/x86
  target access, nonzero C return values, real Win64 register/stack arguments,
  or string/buffer outputs.
- DLL calls with compiler discovery disabled, either in a checkout or a release
  package. The call path has no compilation step and tests are provided, but the
  runtime criterion was not exercised here.
- Actual crashes, timeouts, missing dependencies/exports, repeated DLL unloads,
  or native in-process cancellation. Unit tests verify the cancellation wrapper;
  native execution cases remain opt-in.
- All five injection scenarios: success, load failure, missing export, target
  exit, timeout. Execution PID, test-value mutation, returned data, unload,
  continued fixture response and runtime cleanup have not been measured.
- The existing `windows_e2e` suite and full package runtime verification, which
  start fixture processes and/or execute native code.

The ignored `dll_e2e` suite and `scripts/verify-phase4.ps1` implement the DLL
runtime matrix. `scripts/run-injection-prototype.ps1` implements the independent
five-scenario probe checks and writes evidence only when explicitly executed.
See [phase 4 design and reproduction](phase4.md) for commands and limitations.
No injection success report is fabricated or checked in. This delivery does not
constitute a general injected execution mode or runtime acceptance of the probe.
