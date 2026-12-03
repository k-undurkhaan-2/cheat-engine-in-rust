# Persistent capture and offline analysis

New sequences use V3 and collect full region metadata for windows/ranges on every
frame. See [phase 6](phase6.md) for raw Win32 attributes, field validity, partial
query results, DLL queries and offline region joins. V1/V2 remain appendable in
their original format; create a new sequence to collect the new metadata.

`snapshot capture` creates a `.cersnap` directory that can be read without the
target process. The three independent modes share one format and capture core:

| Mode | Data retained | Sources |
| --- | --- | --- |
| `exact-pool` | Address, typed actual bytes, byte validity and current match state | An explicit exact scan, or an existing exact generation |
| `candidate-windows` | Typed candidates plus shared raw memory windows | Scan recipe/current generation, CT records/groups, JSONL address file |
| `memory-regions` | All selected readable ranges, including subsequent read holes | Explicit range or module, with scan region filters |

Every mode accepts `--sampling fixed` (default) or `--sampling rediscover`.
Fixed capture resolves the initial address/range set once, and rereads it on
every frame. A value no longer matching the query stays in an exact pool, with
`matches: false`; invalid values have `matches: null`. Rediscovery performs a new
first scan, resolves CT pointers, reloads the address file, or enumerates regions
on every frame. Exact rediscovery writes the actual bytes used by that scan's
predicate, without a second target read. It never substitutes the query value.

`changed`/`increased` and other historical generations can seed fixed windows.
Rediscovery needs an explicit first-scan recipe; it cannot use `current-scan`.
Captures use independent scan state. The user's `scan`/`next` session remains
available, and a pinned `ScanView` keeps its generation alive across later scans.

## CLI workflow

Launch the controlled test target and substitute its PID and hexadecimal range:

```text
cer --pid <PID>
scan i32 123456 --start <BASE> --end <END>
snapshot capture 'fixed.cersnap' --mode exact-pool
wait
snapshot capture 'fixed.cersnap' --mode exact-pool --append
wait
snapshot capture 'dynamic.cersnap' --mode exact-pool --sampling rediscover --source scan --type i32 --value 123456 --start <BASE> --end <END> --frames 10 --interval-ms 100 --save-config 'dynamic.json'
jobs
wait
snapshot capture 'windows.cersnap' --mode candidate-windows --source current-scan --before 16 --after 32
wait
snapshot capture 'table.cersnap' --mode candidate-windows --source table --ids 1,2 --before 0 --after 64 --sampling rediscover
wait
snapshot capture 'file.cersnap' --mode candidate-windows --source addresses --addresses 'addresses.jsonl' --before 16 --after 16
wait
snapshot capture 'regions.cersnap' --mode memory-regions --start <BASE> --end <END> --writable true
wait
snapshot capture 'module.cersnap' --mode memory-regions --module 'target.exe'
wait
```

Windows use `[address-before, address+value_width+after)`. Both parameters must
be explicit, including zero. Overlaps share payload blocks but preserve all
candidate/source mappings. For CT, empty/omitted IDs select the table; selecting
a group expands descendants. Script and unsupported entries are listed in frame
`skipped` metadata and are never executed by capture.

Batch commands run synchronously unless `--background` is given. Interactive
captures use the existing `jobs`/`wait`/`stop` mechanism. Ctrl+C cancels capture
or offline verification/export/diff. Frames run serially with scheduled and
actual timestamps; overdue frames start after the previous frame finishes.
`overrun_us` measures finishing beyond the next scheduled slot. No concurrent
catch-up runs occur. The default is one frame; multiple frames require a positive
interval. Manual append can use different frame counts and scheduling intervals.

`--config request.json` loads the full request; explicit flags override supplied
fields. Use `--save-config request.json` to save the resolved request. Append
requires the same process PID, creation time, pointer width, mode, policy, and
source definition and resource limits. The schedule can change; a fixed selection
still refers to frame zero. Restarted targets require a new sequence. A Windows
file lock permits one writer; a killed process automatically releases it.

Offline commands require no `--pid`:

```text
cer snapshot info fixed.cersnap
cer snapshot info fixed.cersnap --frame 1
cer snapshot verify fixed.cersnap
cer snapshot export fixed.cersnap --frame 1 --format jsonl --output samples.jsonl
cer snapshot export windows.cersnap --format csv --output windows.csv
cer snapshot diff fixed.cersnap fixed.cersnap --left-frame 0 --right-frame 1 --output changes.jsonl
```

Exports retain actual bytes, byte validity, type, address and source. Numeric
formatting is auxiliary: use bytes for integer precision, NaN payloads and signed
zero. Window exports include `sample` rows and shared `block` rows; region exports
contain `block` rows. `valid` is a hexadecimal string of one `00`/`01` per byte
in exports, rather than the packed on-disk bitmap. Invalid bytes are placeholders
and must not be interpreted as numerical zero. Export output must be outside the
source dataset and is atomically replaced only after successful completion.

Diff joins stable source keys using bounded external sorting. The sorter stores
keys and payload offsets separately from length-delimited sample JSON, so large
values remain diffable even when their expanded JSON exceeds the 16 MiB metadata
row limit. Sample payloads are loaded only for the current comparison. It reports
set additions/removals, values, validity, match states, window changes and CT address
moves. A missing candidate in an incomplete discovery is `unconfirmed`;
an address absent from an incomplete earlier frame is `newly-observed`.
Region comparisons align absolute byte addresses across different block/range
boundaries. Their statistics use `unit: "bytes"`; pools and windows use
`unit: "records"`. Changed region events carry bounded before/after spans and the
number of changed bytes; invalid bytes do not become numerical zero. `same_process`
reports whether identities agree. There is no ASLR relocation or inferred object
identity across processes. Repeated stable source IDs are rejected by diff.

## Address file and shared request

Each nonempty JSONL line supplies an expression, type and length for variable
types. An optional stable `id` allows tracking a logical record when its address
moves. Without IDs, file row ordinals are the identity, so reordering rows changes
their meaning. Labels are preserved.

```jsonl
{"id":"position-x","address":"[[target.exe+100]+20]+8","value_type":"f32","label":"X coordinate"}
{"id":"header","address":"object_base","value_type":"bytes","length":32}
```

An address file is copied and hashed for every discovery. Fixed sequences reuse
the original copy and resolved addresses. JSON metadata uses hex address strings;
symbolic expressions use the existing address parser. Request JSON is shared by
Rust, CLI, Lua and both C++ hosts; see
[`examples/snapshots/exact-pool.json`](../examples/snapshots/exact-pool.json).
`value_type` strings are lowercase, scan modes lowercase, and region `kind` in
JSON is `Private`, `Image`, or `Mapped` (CLI uses lowercase).

```lua
local result = cer.snapshot.capture {
  output = 'table.cersnap', mode = 'candidate-windows', sampling = 'rediscover',
  source = { kind = 'table', ids = {} }, before = 16, after = 32,
  frames = 5, interval_ms = 100
}
assert(result.frames_written == 5)
print(result.complete, result.last.records, result.last.valid_records)
```

Lua accepts either a data table or a JSON string. The standalone Lua snapshot
entry accepts scan recipes, CT and file sources; it has no access to a CLI's
current scan handle. Existing cancellation hooks are reused. C++ V2 uses
`cer::capture_snapshot(api, request_json, optional_scan_handle)` and
`CER_ENTRY_V2(run)`; the result has frame counts and completeness statistics.
Native scan handles can seed fixed exact pools or windows using `current-scan`.
Incomplete captures are successful with `complete == 0`; operational failure
returns a nonzero status. Already-published frames survive that failure.

## Python and resource behavior

Python 3.11+ needs only the standard library:

```text
python sdk/python/cer_snapshot.py verify fixed.cersnap
python sdk/python/cer_snapshot.py samples fixed.cersnap --frame 1 --limit 10
python sdk/python/analyze.py changes fixed.cersnap --first 0 --last 1
python sdk/python/analyze.py features windows.cersnap --before 8 --after 16
python sdk/python/analyze.py addresses fixed.cersnap --first 1 --output selected.jsonl
python scripts/verify_snapshot_python.py
```

Import `Dataset` for `iter_samples`, `iter_blocks`, `iter_window`, `read_window`
and `verify`. Iterators stream data; `read_window` caps an individual allocation
at 16 MiB. The sample change analyzer joins large sets through SQLite on disk.
Field features examine valid bytes only and expose sample counts per offset.
The `addresses` example writes an address source in UTF-8, preserving stable IDs;
insert an algorithmic filter/ranking step in `address_file`, then capture that
file with `candidate-windows` and either sampling policy to close the analysis
loop. Python `changes` joins pool/window candidates; use CLI diff for aligned
region byte comparisons.
Verify an untrusted or transported dataset before interpreting it. Readers check
versions, checksums, bounds and truncation; SHA-256 provides corruption detection,
not publisher authentication.

Default capture uses at most four scan workers, a 256 MiB buffer budget and 1 MiB
chunks. Index sorting is external, read batches are bounded, and frames never
materialize a vector of all candidates. The budget covers scan/capture/sort
buffers; it is not a cap on the process working set, loaded CT/symbol definitions,
OS file cache or disk. The minimum configured budget is 32 MiB. Value widths must
fit a chunk; context windows can span multiple chunks. `read_attempt_bytes`
includes discovery reads, gap coalescing and retries; `readable_bytes` counts
successfully captured logical bytes (overlapping windows count once).
`read_transferred_bytes` counts actual bytes transferred by those target read
calls, including partial reads and retries.

Discovery completeness and reading completeness are separate. A successful
reread cannot repair an incomplete seed. Modules, CT definitions and symbols are
copied at task start; pointer values remain live. Frames and individual read
blocks carry time ranges. These are observations of a running process, with no
atomic snapshot guarantee. Cancellation, target exit and disk/flush errors leave
published frames and the caller's scan state intact. A filesystem/power-loss
guarantee beyond Windows file flushing and atomic rename is not claimed.
The capture result's `complete` summarizes frames written by that invocation;
inspect frame metadata to assess older frames in an appended sequence.
