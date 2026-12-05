# Architecture

The original memory engine is extended by [precompiled DLL calls](dll-calls.md),
[persistent DLL sessions, x64 injection and Auto Assembler](phase5.md), and
[native region metadata](phase6.md). Precompiled CER and ordinary C calls share
loading, cancellation and reports through `DllInvocation`, `DllResult` and
`NativeContext`. Isolated/inproc ordinary calls need no attached process;
injected execution requires a native x64 target and constructs its service and
call storage inside that process. The host protocols are versioned.
Win64 FFI owns all arguments until return. The [phase 4 probe](phase4.md) remains
a controlled regression fixture alongside the production injected host.

## Components

`ce-core` owns process handles, typed values, address expressions, scan
generations, CT documents, cancellation, and one shared freeze scheduler per
attached process. `MemoryAccess` is the testable process boundary. `ProcessSession`
implements it with Win32 and closes its handle on drop. x64 hosts inspect x64 or
WOW64 x86 targets; target pointer width controls every pointer-chain dereference.

`ce-lua` supplies an embedded Lua 5.3 or 5.4 state and a serial timer event loop.
`ce-native` supplies the C ABI, MSVC compiler/cache integration, DLL execution,
and persistent execution sessions. `ce-injected-host` supplies the native x64
target service. `ce-aa` owns parsing, assembly, patch journals and recovery for
the supported x86/x64 AA subset. `ce-cli` owns the attached session and exposes
commands, a REPL, batch execution, the native host, and the deterministic fixture.
All frontends call the same memory and scan implementations.

## Scan generations

A scan enumerates committed readable regions, applies filters, merges adjacent
eligible ranges, and divides them into bounded blocks. Each block includes a
look-ahead halo so a candidate spanning two blocks is tested exactly once.
Absolute address alignment applies independently of block boundaries.

Workers reuse bounded buffers and visit aligned candidate positions directly.
A successful full-block read needs no per-byte validity buffer; partial reads
use a validity buffer to exclude bytes that were not transferred. Workers build
a candidate bitmap and choose the smaller of two snapshot formats per block:
sampled bytes plus the bitmap for dense results, or eight-byte block-relative
offsets plus actual sampled values for sparse results. Blocks with no candidates
need no snapshot file. Unknown initial and high-hit-rate scans retain the dense
format rather than materializing an address/value record for every candidate.
Each worker appends its blocks to one buffered file and records their offsets,
avoiding a file per block. The write buffer is at most 64 KiB and no larger than
the configured block size. All workers must flush successfully before a new
generation is published; flush errors preserve the previous generation too.

Rescans read the previous generation and retain only candidates that pass the new
predicate. Blocks without candidates are skipped; other blocks are read in full.
Sparse snapshots preserve actual values, including float representations and
wildcard bytes, so comparisons still use the last successful sample. Integer
comparisons retain integer precision, including
the full u64 range. Changed/unchanged compares representations, including NaN
payloads and the sign bit of zero; ordered float scans use numeric comparisons.

An unsuccessful bulk read falls back to page-bounded reads. Unreadable bytes never
participate in matching; results report `complete: false` and unreadable byte
counts. Completeness remains false through rescans because discarded candidates
cannot be recovered without a new first scan. An I/O error, cancellation, or
target exit aborts the new generation and leaves the previous one available.
Successful publication swaps ownership of the generation; its temporary directory
is deleted after the session and all pinned `ScanView` readers release it.
Views expose immutable query/configuration/timing metadata and streaming raw
samples. Pages contain values sampled in the last completed scan,
not live rereads.

The configurable buffer budget bounds worker buffers, not the whole process or
the Windows filesystem cache. Snapshot storage scales with candidate density and
the selected readable range; while rescanning, both old and new generations exist
on disk. `scanned_bytes` describes the logical selected range, including blocks
without remaining candidates during rescans, not physical memory-read traffic.
`snapshot_bytes` counts stored file contents, excluding filesystem allocation
rounding and metadata. A live
process scan is not an atomic snapshot: the target can change during collection.

## Lifetime and threading

The CLI holds at most one script job. In interactive mode it runs on a dedicated
thread so the user can issue `stop` or inspect jobs. Changing processes stops the
job, disables active AA/CT scripts, unloads DLL sessions and stops freezes before
discarding process-specific scan, symbol, table, and Lua state. Switching tables
performs the same script/DLL cleanup and resets Lua state without executing the
imported table's code. Cleanup failure retains the existing session for recovery.

Freeze tasks share one scheduler and re-resolve their pointer chains each tick.
A failed task stops retrying and exposes its error. Process exit stops all tasks.
Writes expose actual transfer counts. Batch writes are independent operations;
no rollback or multi-address atomicity is implied. Read-back verification can
detect a value changed by the target, but does not lock the target.

## Native ABI and isolation

The SDK exports `ce_script_abi_version()` and `ce_script_main(const CeApiV1*)`.
`CeApiV1` carries its size/version, an opaque context, target pointer width, and
callbacks. The ABI uses fixed-width values and caller-owned buffers. The
`CER_ENTRY` wrapper catches C++ exceptions; Rust callbacks catch panics. Status
codes are 0 success, 1 memory transfer error, 2 cancellation, 3 target exit,
4 invalid input/other operation error, 5 panic, and 6 incomplete scan. For code 6,
the scan handle remains valid and `transferred` contains the partial match count;
the caller explicitly chooses whether to consume it. `win32` and `transferred`
preserve memory-error details. Scanner callbacks return result counts in
`transferred`; scan handles are closed explicitly or when the script returns.

The API/context and DLL remain alive until entry returns. Plugins must join their
own threads and must not retain callbacks, buffers, or contexts after returning.
In-process cancellation is cooperative; native access violations or noncooperative
loops can terminate or stall the tool. Native plugins are trusted code.

For CER isolation, the parent starts a `cer-script-host --service` child for each
loaded module and duplicates the target handle into it for invocation. A
versioned session protocol carries requests, typed results and CER logs. The
worker constructs its own core session and calls the same DLL. Ordinary C calls
instead reconstruct an explicit prototype and local argument storage without
requiring an attached target. Native stdout/stderr are captured separately.
One-shot commands use the same registry and unload after completion; persistent
sessions retain the child until unload. Timeout/cancellation terminates and
reaps that child. The legacy stdin bootstrap and temporary JSON report path
remain available through the older isolated-host entry points.

Compilation uses discovered MSVC x64 tools and invokes the compiler directly.
Source, SDK contents, build profile, compiler identity, and SDK environment form
the cache key. Compiler-reported include dependencies are hashed and checked
before reuse. Successful builds get unique artifact directories so an active DLL
is never overwritten. Debug builds include PDBs; Release uses `/O2`. Compile
diagnostics remain available on errors.

## Persistent snapshot pipeline

The `ce-core::snapshot` module owns capture, external index sorting, atomic frame
publication, offline validation/export and source-key diff. Each request selects
one of three modes and one of two sampling strategies. The collector snapshots
symbol/CT definitions, creates a separate scan session for discovery and reads
through the same `MemoryAccess` backend. Dynamic exact pools consume scan samples
directly. Fixed pools/windows/ranges retain the original absolute selection and
discovery completeness. One sequence lock spans capture and append validation.

Frames use packed data files, byte-validity bitmaps and bounded JSON/JSONL metadata.
Overlapping candidate windows share payload blocks. Staging and manifest replacement
keep incomplete frames invisible. See [format](snapshot-format.md) for layouts,
ownership, time semantics and publication order.

`CeApiV2` embeds the unchanged 112-byte V1 prefix and adds `snapshot_capture` at
offset 112. The loader selects version 1, 2 or 3 from the existing version export.
V1 DLLs still receive a V1 header. V2 DLLs receive version 2 and size 120 and use
`CER_ENTRY_V2`. Request JSON is bounded at 16 MiB; optional native scan handles pin
their generation without keeping the handle map locked during capture. Callback
input and result structs remain caller-owned for the synchronous call.

Each isolated CER invocation transfers read-only CT XML, startup symbols and
the duplicated process handle. The host parses CT definitions without executing
scripts. All three execution modes call the identical core collector. Host kill
can leave staging/orphan files, which offline readers ignore.

## Phase 3 extensions

`CeApiV3` retains the 120-byte V2 prefix and appends four callbacks, making a
152-byte x64 table. JSON control requests use an explicit request version and
produce separately readable/closable response handles, so buffer sizing does
not replay a mutation. Raw scan pages fill caller-owned address/value arrays.
All three native modes take an independent CT definition copy at entry. The shared
pointer command dispatcher supplies map/search/rescan and file export, while
adding records to the parent CT remains a CLI/Lua operation.

`ScanView` pins an immutable completed generation. Prefix counts locate the
first result block; sparse pages seek to fixed-width sample records; dense pages
reuse one block and its bitmap rank index. Formatted pages are layered over raw
pages. Online scans and snapshot collectors use the same typed predicates.
Phase 3 introduced V2 snapshot metadata while retaining the payload layouts and
V1 reading. Phase 6 extends new captures to V3 and retains V1/V2 reading and append.

`ce-core::pointer` streams live or valid snapshot bytes into address/value
indices, externally sorts inverse values, and publishes versioned datasets by
renaming sibling staging directories. Reverse traversal keeps a path-local slot
set, preserving shared subgraphs. Results are streamed, externally sorted and
deduplicated before stable page indices are published. Rescan distinguishes
definite target mismatch from unresolved identity/module/coverage cases. See
[phase 3](phase3.md) for schemas, defaults and CT offset order.

Lua backend features are mutually exclusive and all bindings share one source.
The two release executables select the backend before creating a session. Each
MemScan owns a Rust worker and child cancellation token; workers never enter
Lua. FoundLists pin completed generations independently. Script completion joins
unfinished scans and runtime destruction releases them. CT batches snapshot
their ID selection once, use the table's derived index, and release the table
lock before calling Lua scripts.

## Region observations

Phase 6 uses a shared read-only region query to retain full intersecting memory
boundaries, raw Win32 attributes and explicit field validity. Candidate-window
and memory-region captures query current metadata on every frame, including
fixed sampling. Query gaps are recorded separately from unreadable payload
bytes; cancellation or target exit prevents publication of an unfinished frame.

The CER V3 `regions-query` operation uses the existing JSON control callback
without changing ABI layouts. Rust/Python offline readers join windows to the
recorded regions and preserve unknown metadata in legacy datasets. Query and
read intervals can observe different target states; neither is an atomic memory
snapshot. See the [V3 format contract](snapshot-format.md#region-observations-v3).
