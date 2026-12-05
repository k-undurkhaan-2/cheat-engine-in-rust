# Phase 5: persistent DLL sessions, x64 injection, and Auto Assembler

Phase 5 builds on `08a696a13319e8a057ad52b8beb8d2ff925c3172`. CER ABI V1–V3 and
CallSpec V1 retain their layouts and numeric/string/buffer representations.
The distribution includes both Lua runtimes, `cer-script-host.exe`,
`cer_injected_host.dll`, the examples, and AsmTK/AsmJit license notices.

## DLL sessions

Run these commands in a REPL or `--commands` file. IDs in examples must be replaced
with the ID reported after the load's `wait`. In a REPL, load and invoke start
background jobs; wait for each before using its result or unloading the module.

```text
dll inspect "examples/dll/bin/ordinary.dll"
dll load "examples/dll/bin/ordinary.dll" --mode isolated
wait
dll list
dll invoke 1 --entry counter --spec examples/dll/specs/counter.json
wait
dll invoke 1 --entry counter --spec examples/dll/specs/counter.json
wait
dll unload 1
```

The two counter invocations return 1 and 2. After unloading and loading again, the
counter starts at 1. Each isolated module has its own child host. An inproc module
uses a retained library object in the controller process. An injected module uses
a service inside the attached native x64 target. Ordinary C calls reconstruct
their parameters and buffers in that service; CER calls receive a fresh snapshot
of symbols and CT definitions. Controller function/context pointers never cross
the process boundary. Injected CER logs use the protocol; target stdout/stderr
are not redirected.

```text
attach 1234
symbol fixture_value 0x12345678
dll load examples/dll/bin/cer-v3.dll --mode injected
wait
dll invoke 2 --cer --timeout-ms 30000
wait
dll list
dll unload 2
```

`--cer` is exclusive with `--entry`/`--spec`. `dll invoke` supports `--background`.
`dll run`, `dll call`, and `cpp` retain their one-call behavior and accept injected
mode. The default mode remains isolated, with a 30-second default timeout.
`dll inspect` is static: it reports machine type, named/ordinal exports, forwarders,
imported library names and CER entry presence without running a DLL. The ABI version
is queried only in the execution host.

### Injected host load failures

Injected mode first loads `cer_injected_host.dll` beside `cer.exe` into the
target, then connects the service and loads/invokes the requested DLL. A
`LoadLibraryW failed in target` error at this first stage means the requested
DLL entry has not run. Logs or status JSON written by that entry may therefore
be absent; an existing status file may belong to an earlier run.

The error identifies the target PID, injected host path and the target's
`ProcessSignaturePolicy` flags. Enforced `MicrosoftSignedOnly`, `StoreSignedOnly`
or `MitigationOptIn` flags reject unsigned DLLs; audit-only flags do not enforce
that restriction. Chrome renderer processes can enforce such a policy even
when opening the process and creating a remote thread succeed. Also check the
target's access to the host DLL and its dependencies. See Microsoft's
[signature policy documentation](https://learn.microsoft.com/en-us/windows/win32/api/winnt/ns-winnt-process_mitigation_binary_signature_policy).

The loader thread's zero exit value is not a Windows error number. The current
bootstrap does not capture `GetLastError` on that target thread, and querying it
in the controller or another thread cannot recover the loader's error. A failed
policy query is reported separately and does not replace the original failure.

For CER modules that only scan/read/write through CER APIs, `--mode isolated`
runs the DLL in `cer-script-host.exe` while the API still addresses the attached
target PID. It does not require loading either CER DLL into that target. This is
an explicit execution-mode choice: it is unsuitable for modules that depend on
target-local pointers, hooks, globals or other in-process behavior. CER does not
automatically switch modes after a load failure.

## Timeouts and recovery

| Mode | Timeout/cancellation | Safe unloading |
| --- | --- | --- |
| isolated | Cancel, terminate and reap that module's child host | Host resources end with the child |
| inproc | Cooperative token; the call retains its stack and library until return | Refused while executing |
| injected | Request cooperative cancellation and retain the unfinished request | Refused until worker completion |

For a pending injected call, use `dll list`, then `dll wait <id> --timeout-ms 30000`.
Waiting resumes observation of the same request; it never executes the entry again.
If an ordinary C export finishes after the cancellation request, waiting returns
its actual value and output buffers. CER entries retain their own cooperative
cancellation and return-code behavior. `dll list` reports `result_available` after
completion; querying status does not consume that result. Isolated sessions retain
bounded stdout/stderr logs for each call; injected sessions never redirect the
target's standard streams.
An uncooperative call cannot be made safe by freeing its parameters or code. The
target is never terminated to clean up an injected module. Disconnecting the
controller stops new work, requests cancellation, and lets the target service
release libraries after its worker returns. Target exit makes further memory
access unnecessary. Loaders and DLL destructors can also block; timeout does not
make those entry points safe to unload.

The legacy Rust `execute_dll` entry is retained. Its unfinished injected calls are
available through `ce_native::execution_registry()`; prefer an explicit
`DllRegistry` for application-owned sessions.

## Auto Assembler

Use an attached session and the returned activation ID:

```text
aa check examples/aa/code-cave.cea
aa enable examples/aa/code-cave.cea
aa list
aa disable 4
```

For a single foreground invocation, use `cer --pid <pid> aa run script.cea`.
It keeps the patch alive until Ctrl+C or target exit, then performs cleanup.
`aa enable` requires a REPL or command-file session. A command file cleans up on
completion, so include the desired intervening work in the same file.

`autoAssemble(text[, false, disableInfo])` returns success and an opaque activation
reference. Pass that reference back to disable. `autoAssembleCheck(text, enable,
false)` checks through the same frontend and assembler. `targetself=true` is
explicitly unsupported. References cannot be transferred between sessions or
serialized to CT. Checks set `syntaxcheck=true` temporarily, execute Lua blocks,
and restore the preceding value even after errors. They are **not side-effect-free**;
arbitrary Lua I/O and writes are not rolled back. Native AA checks may temporarily
allocate target memory for layout, then release it, without patching existing bytes.

CT import preserves scripts without executing them. Record `Active`, CLI table
activation, Lua MemoryRecord, and table batch activation share the same coordinator.
Repeated activation/deactivation is idempotent. An edit or deletion first disables
the saved active version, including active descendants for deletion.

## Ownership and failure behavior

Each activation records the target PID and creation identity, its session ID,
original source, bytes before and after writes, page protections, allocations and
published symbols. IDs are not reused across sessions. Unknown instructions,
missing symbols, AOB failures and assertions are reported before existing-memory
writes. Code caves are written and flushed before hooks. Layout must converge;
out-of-range branches fail instead of silently extending the hook footprint.

Writes to multiple locations are **not atomic**. On error, restoration walks the
journal in reverse. It compares current bytes and protections against expected
values and refuses to overwrite unrelated changes. `aa list` retains errors and
recovery records when rollback, page restoration or freeing memory fails. Fix the
reported conflict and retry `aa disable <id>`. Without a DISABLE section, the
journal restores original bytes. Saved DISABLE code may restore explicit bytes;
uncovered original patch ranges are restored from the journal. Symbols and
allocations are released only after patches have been withdrawn.

Exit, target switch and CT replacement disable activations in reverse activation
order using an independent cleanup token, then unload DLLs. Failed cleanup keeps
the existing session. A command-file/foreground exit failure retains a recovery
command session; with closed stdin it waits and retries instead of discarding live
resources. A forcibly killed controller cannot run Lua cleanup; the injected host
still detects pipe disconnection independently.

## Reproduction and evidence

Only GitHub-hosted Windows CI executes fixture DLLs, injection or assembled code.
Use `scripts/verify-phase5.ps1` there after `build-phase4-dlls.ps1` and building the
x86 fixture. Its eight acceptance tests run for Lua 5.3 and 5.4, including actual
x86/x64 code-cave execution. `target/phase5/runtime-*.log` and `.json` bind results
to the checkout SHA, workflow run ID, attempt, backend and expected test count.
Fourth-phase regression, package runtime validation and static/unit checks remain
part of the Windows workflow. A successful build alone is not runtime acceptance.

Local validation uses `cargo fmt`, Clippy, unit tests and builds. The new AA unit
tests use mock memory and inspect assembled bytes; they do not execute those bytes.
Use `scripts/package.ps1 -SkipRuntimeVerification` and
`python scripts/verify_package.py --static-only` for local packaging checks.

The examples target the owned `cer-test-target --aa-fixture` process. Its initial
JSON contains `code` and `value` addresses. Register `fixture_code` and
`fixture_value` in the controller, then use the AA/CT/Lua examples. The fixture's
`execute` command returns 7 normally, 42 with the code-cave example, and 43 with
the mixed example. Runtime reproduction follows the hosted-only policy above.
