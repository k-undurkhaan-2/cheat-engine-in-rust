# Compatibility

## Cheat Tables

The supported format is a UTF-8 XML `.CT` document with a `CheatTable` root and
unique numeric entry IDs. Supported value entries are Byte, 2/4/8 Bytes, Float,
Double, String (UTF-8 or UTF-16LE), and Array of byte. Signed integer display,
string/byte lengths, literal pointer offsets, groups, descriptions, and hierarchy
are retained. Pointer offsets are hexadecimal, including negative offsets, and
are dereferenced in reverse XML order as in CE. Module expressions and registered
symbols are resolved at access time.

The table model preserves unknown elements and attributes on export, including
unsupported script content. It does not promise byte-for-byte XML formatting
preservation. Invalid XML and duplicate IDs fail import. Unsupported types,
nonliteral offsets, and unsupported script constructs are reported explicitly;
unsupported entries must not execute. Native AA uses the documented
[Auto Assembler subset](aa-compatibility.md). Grouping is
structural: CE GUI options, hotkeys, dropdown UI, custom types, compressed tables,
trainers, forms, and embedded files are not
implemented. XML DTD/entity declarations are rejected.

Import does not execute Lua/AA or restore activation/freezing. `table run-lua`
explicitly runs the root `LuaScript`. Auto Assembler records support the
documented x86/x64 subset, `[ENABLE]`/`[DISABLE]`, mixed `{$lua}`/`{$asm}`, and
Lua returning assembly text. CLI, CT and Lua APIs share activation ownership,
saved disable code, reverse cleanup and retained recovery records. Reassigning
the current `Active` state is idempotent. Editing or deleting an active script
first disables its saved version. C++ scripts run through `cpp`. See
[Phase 5 lifecycle and recovery](phase5.md).

## Lua 5.3 / 5.4 subset

The distribution includes vendored Lua 5.3.6 and 5.4.9, defaulting to 5.3. Select
one with `--lua-version` when starting a session. It is a trusted scripting environment, not a
security sandbox. Ordinary Lua variables, functions, tables, and coroutines work;
globals persist between successful script calls in one session. Cancellation
hooks apply to coroutines as well as the main Lua thread. A native/blocking Lua
library call cannot necessarily be interrupted until it returns.

| API | Implemented behavior |
| --- | --- |
| `readByte/readShortInteger`, `readSmallInteger`, `readInteger`, `readQword` | Little-endian target reads; optional signed argument for widths below 64 bits; `nil` on memory read failure. Qwords use the Lua integer bit representation. |
| `readFloat`, `readDouble`, `readPointer` | Numeric reads; pointers use target width, not host width. |
| `writeByte/writeShortInteger`, `writeSmallInteger`, `writeInteger`, `writeQword`, `writeFloat`, `writeDouble`, `writePointer` | Return a success boolean; argument conversion errors raise Lua errors. |
| `readBytes(address, count, returnAsTable)` | Multiple byte returns or a 1-based Lua table; at most 16 MiB. |
| `writeBytes(address, ...)` or `(address, table)` | Writes explicit bytes. |
| `readString(address, maxLength, wide)` | Reads through the first terminator or character limit; default 6000 characters. |
| `writeString(address, text, wide)` | Writes encoded text without appending a terminator. |
| `getAddress`, `getAddressSafe` | Integers or supported address expressions; safe lookup returns `nil`. Local-process/export-symbol flags are outside the subset. |
| `registerSymbol`, `unregisterSymbol` | Session-local case-insensitive symbols. The optional CE `donotsave` flag is accepted; symbols are not serialized into CT. |
| `getOpenedProcessID`, `targetIs64Bit` | Attached target identity and width. `openProcess` is a CLI/session action instead. |
| `AOBScan(pattern, protection, alignmentType, alignment)` | String patterns including nibble wildcards; W/X protection filters, no alignment or divisible alignment; returns a zero-indexed StringList or `nil`. At most 100000 results; use the core paginated scanner for larger sets. |
| `getAddressList()` | `Count`, zero-based indexing, `getMemoryRecord`, lookup by ID/description, and `createMemoryRecord`. Call these methods with CE-style dot syntax. |
| MemoryRecord | `ID`, `Description`, `Address`, `CurrentAddress`, `Value`, `NumericalValue`, `Active`, `Type`, `IsGroupHeader`, `OffsetCount`, zero-indexed `Offset`, and `destroy()`. Editing an address/type/offset stops its existing freeze. |
| `createTimer(nil, enabled)` | `Interval`, `Enabled`, `OnTimer`, `destroy()`; callbacks run serially on the Lua thread. |
| `createTimer(delay, callback)` | One-shot timer; callback receives the timer. Extra CE argument forwarding is outside the subset. |
| `sleep`, `getTickCount`, `print` | Cooperative sleep, Windows uptime in milliseconds, and captured script logs. |
| `cer.snapshot.capture(options)` | Shared three-mode/two-policy collector. Accepts a Lua data table or request JSON; returns output location, frame counts and completeness statistics. |
| `createMemScan`, `createFoundList` | Parameterized CE subset, asynchronous scans and generation-pinned, zero-indexed result lists. See [phase 3](phase3.md). |
| `cer.scan.aob(options)` | Range/module/protection filtered paginated AOB results, with explicit completeness and statistics. |
| `cer.pointer.*` | Persistent map/scan/rescan/info/verify/results/export/add_to_table using shared core request models. |
| `cer.table.*` | Hierarchy editing, traversal, export and fixed-ID batch read/write/activation. |
| `autoAssemble`, `autoAssembleCheck` | Shared AA/Lua coordinator with session-bound disable references; `targetself=true` is unsupported. Checks may run Lua and temporarily allocate target memory. See [Phase 5](phase5.md). |

Type constants are `vtByte`, `vtWord`, `vtDword`, `vtQword`, `vtSingle`,
`vtDouble`, `vtString`, and `vtByteArray`. GUI, debugger, standalone allocation/
injection APIs, full CE assembler compatibility, CE threads, and other
undocumented APIs are outside the Lua subset.
Calls fail explicitly or with the normal named Lua undefined-function error.
`AOBScan` raises an error when reads fail within selected readable regions, rather
than presenting an incomplete result as a complete search.
Reading an undefined ordinary Lua variable still returns `nil`.

Lua execution pumps enabled timers until none remain or cancellation occurs.
Disabled timers can be enabled by a later chunk in the same session. Cancellation
or script failure destroys the job's timers. Continuous timers therefore keep a
CLI script job active until stopped.
Changing a data record's `Value` through Lua or `table write` updates its stored
freeze value under the scheduler lock, so a later freeze tick retains the edit.

## Native scripts

Precompiled x64 DLLs support CER V1-V3 and declared Windows x64 C exports in
`isolated`, `inproc`, and `injected` modes. Isolated/inproc CER calls may access
x64 or x86 targets; injected execution requires an attached native x64 target.
Ordinary C calls need no attachment in isolated/inproc mode. One-shot
`dll run`/`dll call` commands and persistent `dll load`/`dll invoke` sessions
share the same lifecycle. The default is isolated with a 30-second timeout.
See [DLL calls](dll-calls.md) and [Phase 5](phase5.md) for ownership contracts.

Isolated cancellation terminates and reaps the module host. Inproc and
injected cancellation is cooperative: busy modules retain their resources
until completion. Pending injected calls can be observed with `dll wait`
without replaying the call. Inproc DLL standard-stream writes can interfere
with JSON output. Ordinary numeric returns are data; CER nonzero returns
are failures. The legacy controlled injection probe remains a regression
fixture alongside the production injected mode.

The `cpp` command compiles the same x64 C++17 DLL for all three execution modes.
Include `cer.hpp`, implement
`int run(const CeApiV1&)`, and use `CER_ENTRY(run)`. The SDK's typed read/write
helpers preserve integer widths. Batch callbacks return one status per request.
The scanner API supports the same typed predicates and paginated result addresses;
it uses default region/resource settings unless the ABI specification supplies
range, alignment, or worker overrides. Core Rust APIs expose the full options.

`isolated` with Debug builds is the CLI default. Use `--profile release` for
measurements and `--mode inproc` for direct calls in the main tool. Independent
mode transfers registered symbols at startup; subsequent parent symbol changes
do not propagate to an already-running worker. All three modes read and write the
actual target through the same Win32 implementation. C++ script cancellation
must be checked via `should_stop` or cancellable API calls.

Native code can call operating-system APIs independently of the SDK. Process
isolation contains ordinary worker crashes; it is not a security boundary or a
guarantee that target writes can be undone. See the ABI ownership and lifetime
contract in [architecture](architecture.md).

V1 ABI layouts and `CER_ENTRY` remain unchanged. V2 adds `CeSnapshotSpec`,
`CeSnapshotResult`, `CeApiV2` and `CER_ENTRY_V2` for persistent capture. Native
exact scan handles can seed fixed exact pools; general scan handles can seed
fixed windows. Explicit scan recipes are required for rediscovery. All three modes
receive target width and use the same capture implementation. The isolated host
also receives a startup copy of CT definitions, without enabling entries or
running scripts. Lua and C++ capture definitions are documented in
[snapshot usage](snapshots.md). No offline script runtime is included.

V3 appends JSON control, response handles and caller-buffer raw scan pages to V2.
`CER_ENTRY_V3` supports extended scans, statistics, pointer operations and CT file
export in all three modes. V1/V2 layouts and semantics are unchanged; new query modes
are available through V3 rather than changing legacy numeric mode codes. C++
uses an independent startup table copy and cannot edit the parent session table.
Phase 6 adds the read-only `regions-query` operation through the existing V3
callback, including raw Win32 fields and validity without changing ABI layouts.
New snapshots use V3; V1/V2 snapshots remain readable and appendable. See
[region metadata](phase6.md) for completeness and legacy-data semantics.
Language differences follow the [Lua 5.4 compatibility notes](https://www.lua.org/manual/5.4/manual.html#8).
There is no syntax retry, bytecode conversion or binary module ABI conversion.
