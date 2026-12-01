# Phase 4: precompiled DLL calls and a controlled x64 injection prototype

## Scope and validation boundary

This phase implements `dll run` for CER ABI V1–V3, `dll call` for explicit C
prototypes, and a separate `inject_probe` Cargo example. `cpp` still compiles
source before executing it. No `--mode injected` or target-resident CER host is
provided. See [DLL usage and the JSON contract](dll-calls.md).

The initial implementation cancelled local live-machine validation. The later
CI follow-up moves DLL/fixture/probe execution to GitHub-hosted Windows runners;
local checks remain static analysis, unit tests and builds. The x64/x86,
two-host baseline described in the request is prior evidence, not a new phase-4
result. See [CI checks and evidence](phase4-ci.md) for the automated runtime
matrix and the distinction between configured checks and observed runs.
No Daybreak model, service, finding, or output is used.

The dated [initial delivery verification record](phase4-validation.md) preserves
the build/unit/static checks observed before the CI follow-up.

## Shared execution design

`DllInvocation` selects CER or an ordinary export; `DllResult` selects a CER
return code or a typed C result plus output buffers. `NativeContext` contains
cancellation and logs with an optional real `ScriptContext`. Ordinary C calls
use no target session. Existing public Rust `run_in_process` and `run_isolated`
signatures delegate to this implementation. V1/V2/V3 ABI structures are unchanged.

The parent validates the spec and PE headers before launching the isolated host.
Bootstrap protocol version 1 has separate CER and export branches. Only the CER
branch duplicates a process handle and sends symbols/CT definitions. The export
branch sends names, typed values and owned buffer descriptions. The child
reconstructs all actual pointers and the CER callback table in its own address
space. Reports carry a protocol version and a typed result; mismatched versions
or result kinds are rejected. The CLI and companion must come from the same
distribution.

Bootstrap writing runs independently of the timeout loop so a large spec or a
non-reading companion cannot block cancellation. All parent exits reap the
child before deleting the capture directory. Specs are capped at 16 MiB; the
internal bootstrap/report limit is 128 MiB to accommodate JSON expansion and
existing table state. In-process timers only cancel tokens and join; they never
unload a running library or terminate its thread. Both modes use the same loader
and call-owned argument storage. C returns use a zero-initialized, aligned
machine-word slot for libffi's narrow integer return rules.

## Controlled probe

The Rust example lives in `crates/ce-native/examples/inject_probe.rs`; its support
code is under `examples/inject_probe/`. `examples/dll/probe.cpp` exports
`DWORD WINAPI ce_probe_main(void*)`. The helper accepts a probe DLL path and a
fixture executable path, starts `cer-test-target.exe` itself, checks its PID and
x64 identity, and obtains a separate process handle with remote-thread/memory
permissions. It accepts no existing target PID. Normal `ProcessSession` rights
are unchanged.

The loader and unloader addresses come from the **target's** module list and
in-memory PE exports. Named and ordinal export forwarders are followed into
loaded modules, with bounded strings, RVA checks and a recursion limit. No
local absolute function address is used in a remote thread. The prototype fails
closed for an unresolved forwarder (including an API-set contract not present
as a target module); it is not a general API-set namespace implementation.

1. Resolve target `kernel32!LoadLibraryW` and `FreeLibrary`, including their
   module forwarders; allocate a UTF-16 absolute probe path in the target.
2. Start/wait for the remote loader thread. Enumerate modules again to find the
   probe's full path and 64-bit base. The DWORD thread result is never used as an
   HMODULE.
3. Resolve `ce_probe_main` from that target module. Allocate a versioned data
   block containing the fixture's own reported test address and parameters.
4. Call the export in a remote thread, wait, then read back the data block.
   Require the execution PID to equal the fixture PID, status zero, and the
   expected before/after values.
5. Call remote `FreeLibrary`, wait, verify the module is absent, release the two
   remote allocations, and ask the fixture for `get`. Require its response to
   contain the modified value before reaping the owned fixture.

`DllMain` is an empty success stub. All memory work is in the explicit export,
which catches access faults locally. The probe starts no worker threads and
retains no parameter pointers after returning. This follows the constraints in
[Microsoft's DLL lifecycle guidance](https://learn.microsoft.com/en-us/windows/win32/dlls/dynamic-link-library-best-practices).

The fixed C/Rust block is 176 bytes, aligned to 8:

| Byte offset | Field | Meaning |
| --- | --- | --- |
| 0 / 4 | `u32 version / size` | 1 / 176 |
| 8 / 12 | `u32 operation / requested_pid` | read/write, timeout fixture, or exit fixture / expected PID |
| 16 | `u64 address` | Test address inside the target, never a parent pointer |
| 24 / 28 | `i32 expected / replacement` | 123456 / 654321 |
| 32 | `u32 executed_pid` | Actual `GetCurrentProcessId()` from the probe |
| 36 / 40 | `i32 before / after` | Observed target values |
| 44 | `u32 status` | 0 success, 1 validation/value failure, 2 access fault; initially UINT32_MAX |
| 48 | `char log[128]` | Bounded, zero-terminated diagnostic |

C++ static assertions and Rust tests check the size and offsets; wire encoding
is explicit little-endian bytes without copying Rust padding. The block's
target address is specific to this controlled protocol and is unrelated to the
ordinary C-call JSON contract, which does not accept raw addresses.

For loading failure, missing export, target exit, timeout or any other error,
the owner terminates and waits for the fixture. Remote allocations are
deliberately not freed by a destructor because a timed-out thread might still
use them. Process exit reclaims the remaining memory/modules. Thread, snapshot
and separately opened process handles use RAII. The stdout reader is joined
after target exit. The final JSON records whether the target was reaped.

## Reproduction and evidence

These commands perform runtime operations. GitHub Actions invokes the same
scripts; they have not been executed on the operator's workstation:

```powershell
# C/CER calls in both hosts, both target widths, and both Lua builds:
./scripts/verify-phase4.ps1
# Independent probe success and one explicit failure scenario:
./scripts/run-injection-prototype.ps1 -Scenario success
./scripts/run-injection-prototype.ps1 -Scenario timeout
# Full five-scenario probe matrix as part of explicit runtime acceptance:
./scripts/verify-phase4.ps1 -IncludeInjection
```

The other probe scenarios are `load-failure`, `missing-export`, and `target-exit`.
The wrapper writes actual output to `target/phase4/injection-<scenario>.json` and
checks the scenario-specific failure message plus target reaping. Success
requires matching PID, 123456 → 654321, returned status/log, absent DLL, two
released allocations, three completed remote threads, and the post-unload
fixture response. No sample success file is checked into the repository as
evidence. The example can also be run directly:

```powershell
cargo run --locked -p ce-native --example inject_probe -- --dll target/phase4/dlls/probe.dll --target target/debug/cer-test-target.exe
```

The `dll_e2e` suite is ignored by default and requires explicit `--ignored`.
It exercises argument/return types, limits, both hosts, V1–V3, x64/x86 targets,
REPL/batch/jobs, isolated crash/timeout, in-process delayed cancellation,
adjacent dependencies, Unicode/space paths, stream capture and repeated unload.
CLI children receive a compiler-free PATH and an unavailable compiler-discovery
root. CI explicitly selects the ignored tests and fails if fewer than all four
tests run. Pure unit tests cover strict schema/ranges, PE rejection,
targetless jobs, cancellation waiting, protocol serialization/layout and synthetic
PE export forwarders without loading the sample DLLs.

Static delivery checks include formatting, Clippy, unit tests for both Lua
configurations, compiling the ignored tests/example, the x86 fixture build,
MSVC compilation of all example DLLs, and dual release builds. Package checks
inspect required files, AMD64/DLL headers, hashes and import tables without
starting binaries:

```powershell
./scripts/package.ps1 -SkipRuntimeVerification
python scripts/verify_package.py --static-only
```

The full `windows_e2e` and package runtime verifier also run in the hosted
workflow. Their original local execution remains deferred. Runtime acceptance
requires successful CI results and retained artifacts; a build or static PE
inspection alone does not prove target execution or cleanup.

## Three execution paths and future CER injection

| Property | Existing isolated host | Direct target probe | Future target-resident CER host |
| --- | --- | --- | --- |
| DLL executes in | `cer-script-host.exe` | Owned x64 fixture | Target process |
| Target access | Duplicated process handle and Win32 memory APIs | Local pointer to controlled fixture data | Rebuilt target-local API implementation/context |
| Interface | CER V1–V3 or explicit ordinary C prototype | Fixed probe export and data block | CER entry plus an IPC lifecycle protocol |
| Logs/results | Versioned child report and captured streams | Bounded block read back by controller | IPC replies, streaming logs and owned result buffers |
| Cancellation | Parent kills/reaps isolated host | On failure terminate the owned fixture | Cooperative target-local token driven by IPC |
| Fault consequence | Host fails; earlier target writes remain | Fixture may fail | Could destabilize the user's target |
| Delivery status | CLI implementation | Standalone prototype, runtime evidence pending | Design only |

A future target CER host must allocate its state inside the target, reconstruct
every callback function pointer there, negotiate ABI version/table size, and
establish ownership for scan/response handles and API buffers. Existing parent
callback and `context` pointers cannot be copied into a target and invoked.

The controller and target host would exchange versioned requests, logs,
responses and cancellation signals over IPC. Request IDs and one-time execution
rules must prevent retries from replaying writes. Process identity and connection
ownership need validation; module unload requires a handshake confirming entry
completion and that no API calls/workers retain target-local context or pointers.
A cancellation request or lost controller connection does not prove that native
code has stopped. A timeout must not automatically unload code or free buffers
under a running thread. Unlike this owned-fixture example, an injected CER host
cannot generally terminate the user's target as its cleanup strategy.

The successful design/build of a probe does not establish a general injected
execution mode, callback portability, arbitrary target compatibility, or safe
recovery from native faults. Those remain work for a separate implementation.
