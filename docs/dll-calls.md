# Precompiled DLL calls

`cer dll run` executes a CER script DLL without compiling its source. `cer dll
call` invokes an ordinary C export from an explicit JSON prototype. Both require
a Windows x64 host and an x64 PE DLL. In isolated/inproc mode, a CER DLL can still
access an attached x86 target through the unchanged V1-V3 API tables.

```powershell
cer --pid 1234 dll run .\my-script.dll --mode isolated
cer dll call .\ordinary.dll --entry add --spec .\add.json --mode isolated
```

The default mode is `isolated`, with `--timeout-ms 30000`. Both commands accept
`--mode isolated|inproc|injected` and `--background`. Injected mode requires an
attached native x64 target. `dll run` requires attachment and the exact
exports `ce_script_abi_version` and `ce_script_main`. A nonzero CER return is a
script failure. `dll call` in isolated/inproc mode requires no target. In every
mode it uses only the declared arguments and never inserts a PID, context,
buffer length, or other implicit argument. Its numeric return, including nonzero
values, is data; a successfully returned `42` produces a successful CLI exit.
`cpp` retains its source compilation/cache step before using the same DLL runner.

## C prototype specification, version 1

For `extern "C" int32_t add(int32_t, int32_t)`:

```json
{
  "version": 1,
  "return_type": "i32",
  "args": [
    { "type": "i32", "value": "7" },
    { "type": "i32", "value": "35" }
  ]
}
```

| Type | Argument representation | Return allowed |
| --- | --- | --- |
| `i8/u8/i16/u16/i32/u32/i64/u64` | `{"type":"u64","value":"18446744073709551615"}` | Yes |
| `f32/f64` | `{"type":"f64","value":"1.25"}` | Yes |
| `utf8/utf16` | `{"type":"utf16","value":"Rust 中文"}` | No |
| `buffer` | `direction`, byte `size`, and `hex` for input | No |
| `null` | `{"type":"null"}` | No |
| `void` | Not an argument type | Yes |

Numeric values must be JSON **strings**. Integers are decimal unless prefixed
with `0x`/`0X`; signed negative hexadecimal values such as `-0x80` are allowed.
Unprefixed `35` means decimal 35, unlike address-expression parsing. Range checks
reject truncation, unsigned negatives, whitespace, and malformed integers.
Floating-point inputs accept normal Rust decimal float syntax, `NaN`, `inf`,
`-inf` (also explicit `Infinity` variants), and negative zero. Finite text that
overflows to infinity is rejected. Returned numbers remain strings, preserving
64-bit integer precision and representing non-finite floats in valid JSON.

Strings become UTF-8 bytes or UTF-16 code units in the process executing the DLL.
Both receive a trailing zero; embedded NUL is rejected. They are input-only and
must not be retained after the function returns. `utf16` matches Windows
`wchar_t*`/`char16_t*`, not platforms with a 32-bit `wchar_t`.

For the example `buffers(const uint8_t*, uint32_t, uint8_t*, uint32_t, uint8_t*,
uint32_t)`:

```json
{
  "version": 1,
  "return_type": "void",
  "args": [
    {"type":"buffer","direction":"in","size":2,"hex":"abcd"},
    {"type":"u32","value":"2"},
    {"type":"buffer","direction":"out","size":4},
    {"type":"u32","value":"4"},
    {"type":"buffer","direction":"inout","size":3,"hex":"00ff55"},
    {"type":"u32","value":"3"}
  ]
}
```

`in` and `inout` require exactly `size * 2` hexadecimal characters, without a
prefix or separators. `out` omits `hex` and starts as all zeroes. A zero-size
buffer has a non-null backing allocation and no accessible payload; use `null`
for an actual null pointer. Output buffers are returned in full, indexed by the
zero-based function argument position (2 and 4 above). Length arguments remain
explicit and must agree with the DLL's header. Bounds cannot be enforced inside
an incorrectly declared native function.

Version, field names, types, values, directions and lengths are validated before
DLL loading. A spec file may be at most 16 MiB and contain at most 64 arguments.
The aggregate argument storage limit is separately 16 MiB, counting numeric
storage, string terminators and the minimum backing byte of empty buffers.
Unknown fields are rejected. `args: []` expresses a zero-argument function.

`--entry` is an exact, case-sensitive exported name. Use a C export with the
Windows x64 C ABI and declare the signature from its header. This phase does
not infer prototypes or support C++ members, structure-by-value arguments,
variadic calls, callbacks, raw address arguments, or pointer returns. Mangled
names are not demangled. Parameter pointers always refer to memory owned by this
call; no numeric target address is converted to a local pointer or sent as one
through the host protocol. The one-shot `dll run`/`dll call` commands release
the module after completion. Use persistent `dll load`/`dll invoke` sessions to
retain state across calls; see [Phase 5 sessions and recovery](phase5.md).

## Results, sessions and cancellation

With `--json`, a successful C call retains the existing `result`/`logs` envelope:

```json
{
  "result": {
    "dll": "C:\\examples\\ordinary.dll",
    "mode": "isolated",
    "execution_seconds": 0.02,
    "invocation": {
      "kind": "export",
      "return_value": {"type":"i32","value":"42"},
      "buffers": []
    }
  },
  "logs": []
}
```

The path and duration above are illustrative. CER results have
`"invocation":{"kind":"cer","return_code":0}`. A void result has
`"return_value":{"type":"void"}`. An output entry is
`{"index":2,"hex":"abcdabcd"}`. Script errors preserve captured `logs` alongside
`error` in CLI JSON. Validation errors that happen before a job starts need no
log field.

Use the same commands in a REPL or `--commands` file. Session command parsing
uses shell-style quoting; forward slashes in Windows paths avoid backslash escape
ambiguities:

```text
dll call "C:/DLL examples/ordinary.dll" --entry answer --spec "C:/DLL examples/answer.json" --background
jobs
wait
quit
```

Interactive script commands run as managed jobs so `jobs`, `wait`, and `stop`
remain available. `--background` allows command files to continue before joining
the job. Include `wait` before the command file ends to collect its result;
ending a session cancels/joins outstanding work. A one-shot startup command with
`--background` emits the running state and then waits for the final result before
exiting; it does not create a detached daemon. Only one script job is active per
session. Ordinary calls have independent cancellation/log storage. In
isolated/inproc mode they work even if no process has ever been attached;
injected mode requires an attached native x64 target.

Each one-shot invocation loads, calls, and releases its DLL after completion.
Persistent sessions retain their DLL until `dll unload`. The library, prototype and
argument buffers outlive the synchronous call. A DLL must stop using all passed
memory and finish its own workers before returning; C++ exceptions must be
handled inside the export boundary.

In isolated mode, each loaded module owns a `cer-script-host.exe` child using the
versioned session protocol. It builds local pointer arguments and returns typed
results. One-shot calls unload the module after completion; persistent sessions
keep the host until unload. Parent cancellation or timeout terminates and reaps
the companion. Standard output/error are captured separately with bounded
per-call log excerpts; temporary capture files can grow for the host's lifetime.
The parent also preserves captured streams when the host fails or crashes.

In process mode, timeout/`stop`/Ctrl+C only records cancellation. CER can observe
it through callbacks; an ordinary C function cannot observe the CER token. The
caller waits until the function returns before releasing arguments and unloading
the DLL. An unresponsive function can therefore block indefinitely. DLL writes
to stdout/stderr in this mode are not intercepted and may corrupt JSON output.

In injected mode, the target-side service owns the library, call arguments and
CER context. Timeout/cancellation retains a pending request until its worker
returns; `dll list` and `dll wait` observe that request without invoking it again.
The service never redirects target stdout/stderr, and cleanup never terminates
the target. See [timeouts and recovery](phase5.md#timeouts-and-recovery).

## Loading and building examples

The loader first validates a regular file, DOS/PE headers, the PE DLL flag, AMD64
machine and PE32+ optional header. It canonicalizes the path and calls
`LoadLibraryExW` with `LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR |
LOAD_LIBRARY_SEARCH_DEFAULT_DIRS`. Adjacent dependency DLLs are supported without
changing the working directory or process-wide DLL search configuration. A
loader error includes the DLL path and the Windows error supplied by the system.
See [Microsoft's loader reference](https://learn.microsoft.com/en-us/windows/win32/api/libloaderapi/nf-libloaderapi-loadlibraryexw).

Injected mode must first load the companion `cer_injected_host.dll` into the
target. Failure at that stage means the requested entry has not run; the loader
thread's zero exit value is not a captured Win32 error. See
[injected host load failures](phase5.md#injected-host-load-failures) for the PID,
path and signature-policy diagnostics introduced in `0.6.2`.

From a source checkout, build the standalone C/CER/probe examples once:

```powershell
./scripts/build-phase4-dlls.ps1
./target/debug/cer.exe dll call ./target/phase4/dlls/ordinary.dll --entry add --spec ./examples/dll/specs/add.json
```

The build script discovers MSVC x64, uses C++17 and a static CRT, and writes to
`target/phase4/dlls`. Build tools are needed to produce DLLs and CER binaries, not
to run the DLL commands. The release package includes precompiled demonstration
DLLs in `examples/dll/bin` alongside sources/specs. A CER example expects the
symbol `fixture_value`; attach a fixture and register its printed value address
before running `cer-v1.dll`, `cer-v2.dll`, or `cer-v3.dll`.

The exact `libffi = 5.3.0` dependency and its transitive version/checksums are in
`Cargo.lock`. Its bundled C library is built statically; the `system` feature is
not enabled. No libffi runtime DLL or compiler process is needed by `dll call`.
Win64 FFI code/dependencies are architecture-gated so building the x86 fixture
does not build/use this FFI path. See [libffi](https://docs.rs/libffi/5.3.0/libffi/)
and the [MSVC build notes](https://docs.rs/libffi-sys/4.2.2/libffi_sys/).

The packaged Rust executables still import `VCRUNTIME140.dll` and Windows CRT
components. A machine without build tools needs a compatible **x64 Visual C++
v14 runtime** installed; libffi's static linkage does not remove that separate
runtime dependency. The package does not bundle the Microsoft redistributable.
Use the [official runtime download guidance](https://learn.microsoft.com/en-us/cpp/windows/latest-supported-vc-redist?view=msvc-170)
and a runtime at least as recent as the MSVC tools used to build the executable.
