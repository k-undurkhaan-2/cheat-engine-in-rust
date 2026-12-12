# Phase 7: Auto Assembler compatibility (0.7.1)

Phase 7 starts at `ba6ba033c536a6df34a424ba0a3b41ebfe153ad7` (0.6.2) and adds
`globalalloc`, `reassemble`, `align`, and static `include`. The CLI, Lua
`autoAssemble` / `autoAssembleCheck`, and CT activation use the same coordinator
and engine. Version 0.7.1 extends that baseline with architecture blocks,
structures, inline Lua, binary assets and tracked native x64 execution. CER ABI
V1–V3, CallSpec V1, and the CT file format are unchanged.

## Shared allocations

`globalalloc(name,size[,near])` allocates session-owned memory and automatically
registers its case-insensitive name. Size follows `alloc`: decimal unless a
numeric prefix/cast overrides it. The same name and exact size reuse the original
address. A different size, an unmanaged name, or changed symbol ownership fails.
The optional near address only selects the first allocation; reuse does not move
it or waive instruction displacement checks. The pool is bounded to 16 MiB of
requested bytes across all its allocations.

```text
globalalloc(shared_counter,16)
[ENABLE]
shared_counter:
dq 2A
[DISABLE]
```

Disabling this script retains the address, bytes and default symbol. Successful
AA writes in a global range are session data. They do not belong to one
activation's persistent patch journal. Explicit DISABLE writes still run; a
failed operation retains conditional restoration and refuses to overwrite bytes
changed afterward by the target. Private allocations and original target memory
retain the existing activation journals and conflict checks. New private/global
code is written and flushed before any outside entry patch is installed.

`registersymbol` is idempotent for a managed global. `unregistersymbol` hides its
name without freeing memory. Its case-insensitive name remains reserved, so a
local `label` cannot shadow it during enable/check or disable/check-disable,
including through saved locals. Clearing the allocation releases that name.
A later `globalalloc` republishes the same address while the allocation remains.
`dealloc` only accepts the current activation's private allocations and diagnoses
global names. A common-preamble `globalalloc` can reuse a pool entry in DISABLE,
but cannot allocate a missing entry there. Check mode may allocate temporarily;
it never publishes names, writes existing globals, or retains successful new
allocations. Failed rollback/release remains visible and retryable.

```text
aa globals
aa disable <activation-id>
aa globals clear
```

`aa list` retains its existing JSON structure. `aa globals` reports name, address,
requested size, target identity, publication status, state and last error.
`aa globals clear` requires no active activation or unfinished activation
recovery. Recover those first with `aa disable <id>`. A failed pool release stays
listed; retry `aa globals clear`. Exit, target replacement and CT replacement
clean activations before the pool. Cleanup failure preserves the session for
retry. If the original target has exited, cleanup only removes local records.

## Reassembly and alignment

`reassemble(address)` reads one existing x86/x64 instruction and encodes it at
the current output address. Relative branch/call targets and RIP/EIP memory
targets are preserved. Ordinary jmp/jcc use near encodings; loop/jcxz variants
keep their native short ranges. Encoding failures never introduce trampolines,
scratch-register sequences or far-branch expansion. `readmem` still copies bytes
without relocation.

Source addresses accept numbers, module expressions, resolved symbols and AOB
results. They cannot read a new allocation from the same operation. The planner
reads at most 15 bytes incrementally, stopping at the end of the instruction, so
an unreadable following page does not invalidate a complete instruction. It
caches the decoded instruction across layout iterations and rechecks the source
bytes before committing writes. Invalid/truncated instructions, overflowing
addresses and out-of-range displacements include source locations.

`align boundary [fill]` and `align(boundary[,fill])` pad from the current address
to the next positive multiple of boundary. Both values use AA hexadecimal
defaults; fill defaults to `00` and keeps its low eight bits. Non-power-of-two
boundaries are supported. Already aligned addresses emit no bytes. Padding
participates in layout convergence, allocation bounds, overlap and the 16 MiB
output limit; zero boundaries and address overflow fail.

The locked `iced-x86 = 1.22.0` dependency only enables `std`, `decoder`, `encoder`,
and `instr_info`. Ordinary text assembly continues through AsmTK/AsmJit. The
distribution includes the iced MIT license and its dependency notices, and needs
no external decoder, assembler or compiler at runtime.

## Static includes and source locations

`include(path)` accepts a literal path, optionally quoted. A missing extension
adds `.cea`. An AA file resolves relative paths from its directory; a CT record
uses the loaded CT file's directory. Nested includes use the included file's
directory. Anonymous text, including Lua `autoAssemble` arguments, uses the
session's captured startup directory. Absolute paths are read as specified.
There are no executable-directory or other implicit search paths.

Fragments may contain AA definitions, labels, instructions and nested includes,
but no ENABLE/DISABLE sections or Lua/ASM markers. Includes expand before any
Lua executes, capturing dependencies from the common, ENABLE and DISABLE parts.
Disable uses this snapshot even after dependencies are edited/deleted or the
working directory changes. Saving the CT elsewhere does not rebase the loaded
table or its active snapshot. In-memory CT parsing has no file origin.

Comments and quoted strings, including Lua long strings/comments, do not expand
fake includes. Canonical paths detect cycles; depth is limited to 32 and expanded
source to 1 MiB. `define` is not applied to filenames. An include returned by an
embedded Lua block is rejected. Lua can construct a complete text containing a
static include and pass it to `autoAssemble`.

The Rust `SourceDocument` retains original text, origin, expanded text and line
mapping. `Diagnostic` retains `line`, `column`, and `message`, adding optional
`origin` and `include_trace`. Anonymous diagnostics keep the prior format.
Generated Lua assembly is attributed to its Lua block. `LuaRuntime` adds
`aa_enable_with_origin`, `aa_check_with_origin`, `aa_globals`, and
`aa_clear_globals`; existing text entry points remain available. `syntaxcheck`
is set temporarily and restored, but arbitrary Lua side effects are not rolled
back by check or failed activation.

## Examples and verification

The portable package includes [shared data](../examples/aa/phase7/shared.cea),
[reassembly/alignment/nested includes](../examples/aa/phase7/reassemble.cea),
[Lua reuse](../examples/aa/phase7/shared.lua), and
[CT records](../examples/aa/phase7/compatibility.ct), with all fragment files.
The code example targets only `cer-test-target --aa-fixture`: register
`fixture_code` from its JSON `code` address before activation. It changes the
fixture's return value from 7 to 42, and disable restores 7.

```text
attach <fixture-pid>
symbol fixture_code 0x<fixture-code-address>
aa check "<absolute-package-path>/examples/aa/phase7/reassemble.cea"
aa enable "<absolute-package-path>/examples/aa/phase7/reassemble.cea"
aa list
aa globals
aa disable <activation-id>
aa globals clear
```

For the Lua example from another working directory, set `CER_PHASE7_EXAMPLES`
to the absolute `examples/aa/phase7` directory before starting the session.
CT-relative includes need no such setting.

Local checks use mock memory and encoded bytes only: format, Clippy, workspace
unit tests and builds. Native generated code executes exclusively on owned x86
and x64 fixtures in GitHub-hosted Windows acceptance. The independent
historical 0.7.0 `phase7_e2e` suite had **5 tests per Lua backend**, spanning relocation, shared
data, alignment, Lua/CT snapshots, CLI file origins, command EOF, CT/target
replacement and target exit. `scripts/verify-phase7.ps1` records source SHA, CI
run/attempt, backend, architectures, expected/actual counts and verdict.

The package suite additionally extracts the distribution archive, runs shipped
nested dependencies from a different directory with compilers absent from PATH,
and checks `aa run` Ctrl+C cleanup for Lua 5.3 and 5.4. Phase 4–6 suites remain in
the Windows workflow. Hosted evidence is attached to each workflow run as
`phase7-runtime-lua53`, `phase7-runtime-lua54`, and `phase4-package-evidence`.
The v0.7.1 suite passes **14 named tests per Lua backend**, including the nine
new script/execution cases. Its complete hosted run also passes 200 workspace
tests per backend, including 70 AA unit/mock tests and 21 Lua AA regressions,
plus the retained Phase 4–6 and compiler-free package suites. See the
[0.7.1 validation record](releases/0.7.1.md) for the immutable source and run,
and the [0.7.0 record](releases/0.7.0.md) for historical results.

Compatibility references and deliberate CE differences are recorded in the
[AA compatibility table](aa-compatibility.md). Version 0.7.1 adds native x64
threads and library loading. C blocks and general conditional preprocessing
remain outside this increment.

## Target architecture blocks (0.7.1)

Pair each `[32-BIT]` or `[64-BIT]` with its matching closing marker. Selection
uses the attached target's pointer width, including a 32-bit target controlled
by the 64-bit CLI. Selection happens before reading include dependencies and
before executing Lua, for both ENABLE and DISABLE snapshots.

```text
[ENABLE]
[32-BIT]
include(fragments/x86)
[/32-BIT]
[64-BIT]
include(fragments/x64)
[/64-BIT]
[DISABLE]
```

The inactive fragment need not exist. Blocks may nest up to 32 levels, but must
close within their source file and section. Crossed, unmatched and unclosed
markers are errors even in inactive branches. Diagnostics retain the original
line and include chain. Architecture-looking text inside Lua strings or comments
is ordinary Lua content. Rust callers loading a source snapshot should use
`SourceDocument::load_for_target` with the target pointer width; the original
`load` entry point retains host-width selection for compatibility.

## Structure offsets (0.7.1)

Structures define packed offsets without allocating or writing memory. Add
padding explicitly with placeholders or reserve counts; reserve counts are
decimal. Field names are case insensitive. Qualify a field when multiple
structures use its name; an ambiguous short name is rejected when referenced.

```text
struct Packet
Tag: db ?
Count: dd ?
Values: resq 2
endstruct
```

This declares `Packet.Tag = 0`, `Packet.Count = 1`, `Packet.Values = 5` and
`Packet_size = 21`, plus unique `Tag`, `Count` and `Values` aliases. The `ends`
terminator is also accepted. Use `alloc(packet_data,Packet_size)` separately
when storage is needed. Existing registered symbols are never replaced by
structure aliases; duplicate fields and size arithmetic overflow are errors.

## Inline Lua calls (0.7.1)

`luacall(code)` executes one line of Lua and discards its return values. Nested
calls, tables, escaped strings, long strings and Lua comments retain their Lua
meaning. Close the directive before a `--` line comment. For example:

```text
luacall(local t = {value = ')'}; print(t.value))
```

All `{$lua}` blocks expand first, then inline calls run in source order through
the same CLI, Lua and CT coordinator. Both kinds of Lua execute during checks
with `syntaxcheck = true`; the previous global value is restored on success,
failure and nested checks. Errors point to the originating file/include chain
or the Lua block that generated the call. Lua side effects are not rolled back.

## Binary dependencies (0.7.1)

`loadbinary(address,path)` writes raw file bytes at the supplied address before
ordinary assembly writes. It does not move the assembly cursor. File names are
literal, with no define expansion or implicit extension/search directories.
Relative paths use the containing source/include file, the CT directory, or the
session's original working directory for text-only scripts.

Both selected-architecture sections snapshot their binary dependencies together
with static includes before any Lua executes. Changes to files or the working
directory therefore cannot change a saved DISABLE operation. Lua-generated
`loadbinary` directives are rejected. Binary snapshots have a separate combined
16 MiB limit and retain raw bytes; the existing 1 MiB text and 16 MiB emitted-data
limits also apply. Checks read dependencies but do not apply their patches.

Binary writes use the same conflict checks, protection changes and recovery
journals as assembly writes, including partial-write failure recovery. Overlap
with another binary or assembly write is an error.

## Tracked library loading (0.7.1)

`loadlibrary(path)` requires a native x64 target. A missing extension becomes
`.dll`; paths otherwise follow the same literal containing-file/CT/session
directory rules as includes and binary assets. After all Lua blocks expand,
inline Lua calls and library loads run in their source order before assembly
planning. Checks really load DLLs and run Lua, while AA patch writes remain
unapplied. A successfully loaded DLL remains in the target even if planning
later fails, a script is disabled, or the session closes.

The native backend requests thread rights lazily, checks the actual process
handle's creation identity, resolves the loader in the target, and confirms the
full module base through module enumeration. It never treats a DWORD thread
exit code as an x64 module pointer. A repeated canonical path reuses its loaded
module. Exports are available inside AA as `module.dll.Export`,
`"module.dll".Export`, or a unique short name; registered user symbols retain
precedence.

Every native operation has an ID, target identity, source location, activation
association, state, result and error. A cancelled or timed-out wait leaves the
loader handle and its parameter allocation alive for a later wait. Session
cleanup retains the session while an operation still owns resources.

```text
aa executions
aa wait 1 --timeout-ms 30000
aa libraries
```

Explicit waits default to 30 seconds; `--timeout-ms 0` waits indefinitely and
Ctrl+C ends only the wait. The Rust methods are `aa_executions`, `aa_wait` and
`aa_libraries`; Lua exposes `cer.aaExecutions()`, `cer.aaWait(id[,timeoutMs])`
and `cer.aaLibraries()`. Existing `autoAssemble`/`autoAssembleCheck` tuples
and `aa list` JSON remain compatible. Successful CLI checks also include
`library_executions` for operations created during that check.

Rust hosts may supply a mock or custom `AaExecutor` through
`Engine::with_executor` and `LuaRuntime::with_aa_executor`. The original
constructors remain available; the Lua runtime's default native backend opens
no execution handle until a native operation is requested.


## Asynchronous workers and recovery (0.7.1)

`createthread(address)` starts a native x64 worker after all patches have been
written, instruction caches flushed, and symbols published. The worker receives
a null parameter. The command returns immediately and its execution ID remains
visible through the query APIs. Checks only validate thread directives and never
start their threads. The x86 path reports an explicit unsupported-operation
error before allocation or execution.

Each activation gets one saved DISABLE attempt, marked as started before Lua
or native effects can run. This also applies when a worker started but enable
later failed. Stop writes to private allocations take effect immediately.
Automatic patch/protection restoration and memory release wait for AA workers;
a live worker conservatively retains the session's AA resources.

A normal disable waits at most five seconds. Timeout, cancellation, conflicts
or cleanup failure preserve a recovery handle, journal and allocations. Retrying
`aa disable` waits and cleans up without replaying Lua, loading libraries or
starting the same worker again. Native and Lua side effects are not rolled back,
and workers are never terminated forcibly.

Session cleanup first sends each activation its saved stop action, then waits
collectively and reclaims resources. Cleanup failure preserves the original
session. Target exit discards local handles and records without writing to a
reused PID. Loaded DLLs remain owned by the target process throughout.

### Ordered thread barriers

`createthreadandwait(address[,timeout])` supports native x64 targets. Its timeout
is decimal milliseconds; an omitted, zero, or negative timeout waits indefinitely.
Checks validate the complete script without creating threads. Layout, read
dependencies, conflicts, every patch's original bytes and all protection ranges
are fixed before the first stage. Each wait point commits the preceding writes
(binary assets first), flushes code, publishes symbols, starts its thread with a
null argument, and waits without the shared symbol lock. Only completion permits
the next stage. Asynchronous `createthread` calls start after the final stage.

Timeout and cancellation end the wait, leaving execution records, journals and
allocations available for `aa wait` and the saved DISABLE stop opportunity.
Threads do not trigger a second assembly pass, and arbitrary thread effects are
not rolled back. DISABLE's first stage runs before collective cleanup starts
waiting; subsequent stop stages share the five-second cleanup budget. An
interrupted DISABLE drops its uncommitted continuation. Retrying waits and
reclaims resources without repeating Lua, loading a DLL, or starting a thread.
