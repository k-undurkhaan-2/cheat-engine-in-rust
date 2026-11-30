# Phase 3: scanning, persistent pointers and script APIs

The host remains Windows x64; target pointers may be x86 or x64. GUI, Linux,
Auto Assembler, debugging, remote code execution and a general offline script
runtime are outside this release. File-only pointer and snapshot commands do
not require an attached process.

## Select the Lua runtime

```powershell
.\scripts\package.ps1
target/dist/cer/cer.exe --json runtime
target/dist/cer/cer.exe --lua-version 5.4 --pid <PID>
```

The package contains `cer.exe` with Lua 5.3.6 and `cer-lua54.exe` with Lua 5.4.9.
Both use the locked vendored dependency, so installing Lua is unnecessary.
`--lua-version 5.4` dispatches before session creation to the sibling executable;
the companion checks the package version and backend, and dispatch is limited
to one hop. Arguments, cwd, standard streams, exit code and shared-console
Ctrl+C are preserved. Selecting 5.3 from the 5.4 executable works the same way.
Interactive commands and command files cannot change the runtime mid-session.
`runtime`, `cer.runtime()` and Lua `_VERSION` report the actual selected runtime.
All files, CT main/record scripts and timers share that runtime and its existing
global-state lifecycle. Lua 5.4 language changes follow the
[official compatibility notes](https://www.lua.org/manual/5.4/manual.html#8).
No fallback after syntax errors or cross-version bytecode/module conversion is
performed. Build with exactly one Cargo feature, `lua53` or `lua54`.

## Numeric scans and result generations

`greater-than` and `less-than` accept a value on first/next scans;
`increased-by` and `decreased-by` compare against the preceding successful
generation. Integer arithmetic retains all 64 bits and cannot wrap into a
match. Cancellation or failure preserves the preceding valid generation.

```text
scan u64 9007199254740993 --mode greater-than --module game.exe
next 8 --mode increased-by
scan f32 12.00 --rounding rounded --start 100000 --end 200000
scan u32 7 --copy-on-write false --address-suffix 3C --alignment 4
results --offset 100000 --limit 100
```

`--copy-on-write true|false` selects yes/no; omit it for any. Address suffixes
are hexadecimal (1..16 digits, optional `0x`), matched against absolute
addresses. An explicit step and suffix are intersected. With only a suffix,
the scanner uses byte alignment. Other range/module/protection/kind filters
retain their previous meanings. CLI/core range ends are exclusive; CE Lua
`firstScan` accepts an inclusive end.

Float modes use the pinned CE
[memscan.pas implementation](https://github.com/cheat-engine/cheat-engine/blob/ec45d5f47f92a239ba0bf51ec5d04a7509c3fd37/Cheat%20Engine/memscan.pas):

| Mode | Exact-match semantics |
| --- | --- |
| `native` (default) | Existing numeric equality and optional epsilon |
| `rounded` | Round to the input's decimal places, using ties to even |
| `extreme-rounded` | One decimal step below/above input; inclusive for f32, exclusive for f64 |
| `truncated` | `[input, input + decimal_step)`, also for negative input |

Trailing zeros matter: `1.0` and `1.00` have different precision. Scientific
notation uses zero decimal places as in the pinned source; a scientific input
with a fractional numeric value is not first rounded to an integer. A nonzero
epsilon cannot be combined with any CE mode. NaN never matches numeric equality;
Native infinity equality and signed-zero equality retain existing behavior.
Changed/unchanged compare raw bytes. Delta arithmetic rejects non-finite results.
Known differences: calculations use Rust f64/f32 and ties-to-even rather than
the Pascal platform's intermediate precision; decimal halfway representation
can differ at very large magnitudes. f64 delta matching keeps full f64 precision
instead of CE's single-precision delta intermediate. No percentage scan is
implemented. Threshold/range endpoints use the selected input precision, not
the wider exact-match intervals.

Rust `ScanView::raw_page(offset, limit)` returns address, value type and raw
bytes. A view pins a completed generation across subsequent scans. Block prefix
counts, direct sparse seeks and a bounded dense-block/rank cache support random
and sequential pages. Formatted pages use the same path. A page is limited to
100,000 rows and 64 MiB of sample data. New snapshots use V2 query/region metadata;
V1 reading, verification, export, comparison and unchanged-definition append
remain supported. See [the format](snapshot-format.md).

## Persistent pointer workflow

```text
pointer map session.cerptrmap --start 100000 --end 90000000
wait
pointer scan 12345678 paths.cerptr --map session.cerptrmap --max-depth 5
wait
pointer results paths.cerptr --offset 0 --limit 25
pointer verify paths.cerptr
wait
pointer export paths.cerptr selected.ct --format ct --type i32 --limit 25
wait
pointer add-to-table paths.cerptr --type i32 --limit 10
```

In interactive mode, long operations create a job; use `jobs`, `wait`, `stop`
or Ctrl+C. Batch/single commands wait by default; `--background` is explicit.
Without `--map` or `--snapshot`, scan/rescan captures live memory first.
`--snapshot capture.cersnap --frame 0` selects a memory-regions frame, with full
validity checks, without attachment. Offline addresses are hexadecimal literals.
Use a new output directory for every published map/result set. A map built with
source filters keeps those filters; changing them requires a new map.

Defaults: depth 5, signed offsets `0..2048` (`0x800`), pointer-width alignment,
both module and absolute roots, 256 MiB temporary budget, 1 MiB blocks and at most
4 workers. Current map extraction/search use one worker; this bounds I/O while
external sorting and cached index reads stay within the budget. `--min-offset`
and `--max-offset` are signed decimal values; `--alignment` may be 1 for unaligned
slots. A search alignment must be a multiple of the map's capture alignment.
`--root-module NAME`, `--no-module-roots`, `--no-absolute-roots`,
`--absolute-start` and `--absolute-end` narrow root selection. Module slots are
normalized to module name/RVA; other roots retain address and process identity.
Paths cannot repeat a pointer slot, but distinct paths can share nodes.

There is no implicit result cap. `--max-results N` deliberately truncates and
marks the report incomplete when the cap is reached (even if it coincides with
the exact total). `source_complete` describes the selected source's readable
coverage, `request` records search bounds/filters, and `search_complete`/`truncated`
describe enumeration. Complete coverage within a filtered source does not mean
the whole process was captured. Ordinary complete reports can contain zero paths.

After a restart, capture a new map and rescan against the new target:

```text
pointer rescan paths.cerptr 87654321 restarted.cerptr --map restarted.cerptrmap
wait
pointer info restarted.cerptr
```

Module roots resolve by name and RVA at the new module base. Absolute roots are
eligible only when PID, creation FILETIME and pointer width all match. Rescan
keeps matched and unconfirmed paths, discards definite target mismatches, and
leaves the original directory unchanged. Missing/ambiguous modules, unavailable
slots, coverage gaps and changed identity produce `unconfirmed` with a reason.
Unconfirmed paths remain eligible for a later rescan. The original search bounds
are retained; a rescan validates existing paths rather than inventing new ones.
CSV/JSONL/CT export and add-to-table use `--offset`/`--limit`. CT requires `--type`;
the path's internal dereference-order offsets are reversed exactly once for CT.
Exported unconfirmed rows are labeled and should be inspected before activation.

### Directory layout

`.cerptrmap` V1 contains `map.json`, `addresses.bin` and `values.bin`. Each binary
record is two little-endian u64s: `(slot, value)` and `(value, slot)` respectively.
They are sorted, with unique slots. Metadata includes identity, modules, selected
regions, capture interval, valid/requested bytes, alignment/options, counts and
SHA-256/size for both indices. Cross-block values enter an index only when every
byte is valid. Sorting uses bounded runs and a 32-way merge.

`.cerptr` V1 contains `results.json`, `paths.jsonl`, `pages.bin`. Results are
sorted/deduplicated by the canonical serialized path; the page index has u64
`(byte_offset, byte_length)` pairs. Rows contain `path`, `status`, optional
`reason`; roots are tagged `module` or `absolute`. `identity` retains the original path identity/width and
`source_identity` records the latest source, allowing an unconfirmed width
mismatch to recover on a later compatible rescan. Stable pages are bounded at
100,000 rows/64 MiB. Verification checks sizes, hashes, sorting, row/index bounds
and counts. Files are staged in a sibling temporary directory, flushed and
published with a directory rename. Cancellation, collisions and I/O errors do
not replace published directories; interrupted unreferenced staging directories
can be removed after the writer has exited. `file_bytes` counts binary/JSONL
payload; `peak_file_bytes` is a conservative temporary-file upper bound.

## Lua scan and pointer APIs

```lua
local ms = createMemScan()
ms.firstScan(soExactValue, vtDword, rtRounded, '123', nil,
             startAddress, endAddress, '+W-C', fsmAligned, '4',
             false, true, false, true)
ms.waitTillDone()
local fl = createFoundList(ms)
fl.initialize()
for i = 0, fl.Count - 1 do print(fl.Address[i], fl.Value[i]) end
assert(fl.Complete) -- Stats contains full scan statistics
ms.nextScan(soIncreasedValueBy, rtRounded, '1', nil,
            false, true, false, true, false, nil)
ms.waitTillDone()
-- fl still references the preceding generation until explicitly reinitialized.
fl.deinitialize()
fl.initialize()
fl.destroy()
ms.destroy()
```

MemScan supports `firstScan`, `nextScan`, `newScan`, `waitTillDone`, `getProgress`,
`destroy` (dot or colon calls). Progress uses byte units in the CE-named
`TotalAddressesToScan`/`CurrentlyScanned` fields and exposes `ResultsFound` and
`running`. No Lua callbacks run on scan workers. Returning from a script task
cancels/joins unfinished child scans; destroy and runtime disposal also release
them. FoundList initialization while a scan runs, missing initialization, using
destroyed objects and out-of-range indices fail explicitly. `Count`, `Address`,
`Value`, numeric indexing and `getCount/getAddress/getValue` are supported.
Deinitialization releases the pinned view. Unsupported percentage/named scans,
GUI callbacks, binary/custom types and case-insensitive string scans fail clearly.
`isNotABinaryString` is accepted for supported non-binary types.
The CE `fsmAligned` string parameter is hexadecimal (`'10'` means 16),
as in the pinned implementation; CLI/core numeric alignment fields are decimal.

`cer.scan.aob({pattern='DE AD ?? EF', module='game.exe', start='0x1000',
['end']='0x9000', copy_on_write=false})` returns an initialized FoundList with
`Complete`/`Stats`; inspect them before treating a partial result as exhaustive.

`cer.pointer.map/scan/rescan/info/verify/results/export/add_to_table` accept a
Lua data table or JSON string. Names and fields match the core command models:

```lua
cer.pointer.map({output='session.cerptrmap', input={options={module='game.exe'}}})
cer.pointer.scan({input={map='session.cerptrmap'}, request={
    output='paths.cerptr', target='0x12345678', max_depth=5,
    min_offset=0, max_offset=2048 }})
local page = cer.pointer.results({directory='paths.cerptr', offset=0, limit=20})
local added = cer.pointer.add_to_table({directory='paths.cerptr',
    value_type='i32', offset=0, limit=10})
```

## CT hierarchy and batches

```text
table tree 1
table move 3 --parent 1 --position 0
table set 3 description 'Updated label'
table batch read --ids 1,3 --recursive
table batch write --ids 3,4 --values '{"3":"100","4":"200"}' --verify
table batch activate --ids 1 --recursive --include-scripts
table batch deactivate --ids 1 --recursive --include-scripts
```

Omit `--parent` to move to the root; child positions are zero-based. IDs, unknown
XML and sibling order are retained, cycles rejected. Description/hierarchy edits
keep active states. Address/type/length/offset edits stop affected freezes first.
A derived index prevents reparsing the whole table for each batch record.

Lua equivalents are `cer.table.list(ids, recursive)`, `move(id,parent,position)`,
`set(id,field,value)`, `add(description,type,address,parent)`, `remove(id)`,
`export(path)` and `batch(options)`. Batch options contain `operation`, `ids`,
`recursive`, `include_scripts`, `stop_on_error`, `verify`, `values` (ID-to-string
map). Omitted IDs select all records. IDs are expanded/deduplicated once at batch
start, in table order. Activation is parent-first, deactivation child-first.
Scripts require explicit inclusion; data records are the default. Script calls
run without the table lock and only successful calls change active state.
Script-driven structural edits do not change the batch's fixed ID selection.
Each result reports success/failed/skipped, bytes transferred, value/error.
Default behavior continues after errors; stop-on-error skips remaining items.
Completed writes are not rolled back. Loading/importing never runs scripts.

## C++ ABI V3

Use `int run(const CeApiV3&)` and `CER_ENTRY_V3(run)`. `cer::control(api,json)`
executes a version-1 JSON request once and reads/releases its response handle.
Supported operations are `scan-begin` (`value_type`, `query`, `options`),
`scan-next` (`handle`, `query`), `scan-stats` (`handle`), `pointer` (`command`,
including its `operation`) and `table-export` (`output`). The same JSON models
are used by Rust/Lua. `cer::raw_scan_page(api,handle,offset,capacity,width)` fills
caller-owned addresses and contiguous raw sample bytes. Close scans with the
unchanged V1 `scan_close` callback in `api.base.base`.

Response handles and scan handles are independent. A response is at most 64 MiB;
outstanding responses are limited to 128 MiB. Struct sizes/request versions are
validated, exceptions are caught at the C++ entry point, and Rust objects never
cross the ABI. Both native execution modes use an independent table copy and
support CT file export, with no parent-table mutation protocol. See the executable
example [phase3_probe.cpp](../examples/cpp/phase3_probe.cpp) and
[SDK](../sdk/cer.hpp). V1/V2 remain source/binary compatible.

## Verification and measurements

Run the workspace suite and Clippy separately for each backend, then
`scripts/verify_snapshot_python.py` and `scripts/verify_package.py`. The fixture
publishes heap and module pointer roots for x86/x64 restart tests. Pointer tests
compare against an independent forward exhaustive oracle; lifecycle, partial
coverage, bad hashes, cancellation and publication collisions are covered.
`measure-scans.ps1` compares old/new release behavior;
`measure-phase3.ps1` measures the new workflows at 64/256/1024 MiB with three
fixed-seed repetitions and reports CPU, elapsed time, process peak working set,
source read counts and logical disk usage. Results belong in the performance
report with the measured executable hash and explicit measurement limitations.

The Windows verification suite contains 74 tests per Lua backend: 19 real-process
CLI/native integration tests, 5 core unit tests, 24 scan/table tests, 4 pointer
oracle/lifecycle tests, 17 snapshot tests and 5 Lua runtime tests. Both backend
suites passed on the implementation host, including the x86 target fixture.
Clippy uses `-D warnings`; the mutually exclusive backends are checked separately.
The package verifier additionally exercises paths containing spaces, interactive
and command-file sessions, standard streams, working directories, exit codes,
Ctrl+C, and missing or incompatible companion executables. Python comparison
covers 12 combinations (24 frames) across six snapshot modes and two target
widths, including legacy V1 reading and V2 output.

See [performance measurements](phase3-performance.md) for raw evidence, repeated
comparisons and the separate combinatorial pointer workload.

The Windows PR workflow also builds the retained `4cf6246` baseline and compares
it with the current release on a fresh runner. It records full three-repeat scan
matrices, paired follow-ups, and nine-pair stability checks for remaining elapsed
flags in the `phase3-benchmarks` artifact. Builds finish before measurements begin.
Documentation-only follow-up commits skip this additional benchmark job's work;
runtime, SDK, script and workflow changes rerun it.
