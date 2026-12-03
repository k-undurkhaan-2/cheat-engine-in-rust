# CER snapshot directory format, versions 1 through 3

New datasets use version 3. Both Rust and Python accept versions 1 through 3 and
require each frame's version to match its manifest. The binary layouts below
are unchanged. V2 adds `rounding` to query definitions and `copy_on_write` plus
`address_suffix` to selection options; it also admits threshold/delta modes.
Region COW metadata is `true`, `false`, or unknown (`null`/absent). Old V1 frames
remain unknown, never inferred as false. Defaults are omitted in serialized
definitions to retain V1 compatibility. V1 can be appended using its original
definition; new query/filter semantics are rejected before publication.

V3 adds per-frame region observations to candidate-windows and memory-regions.
V1/V2 remain readable and appendable in their original format; appending does
not upgrade their metadata. Start a new V3 series to collect native region
attributes. Binary layouts and the native CER V1/V2/V3 ABI tables are unchanged.

## Region observations (V3)

Every window/range frame has `regions`, `region_query` and
`stats.region_metadata_complete`. `regions` is ordered and disjoint and retains
the full native `base,size` of each region intersecting the selected windows,
including committed, reserved, free, guard and inaccessible regions. It is not
clipped to captured bytes, and `allocation_base` is not substituted for `base`.
Overlapping windows share observations. Fixed captures reuse selection addresses,
but query their current regions again before reading bytes in every frame.

Each region's `win32` object stores unmodified `state,protect,type,allocation_base,
allocation_protect,valid_fields`. Flags are u32 integers; allocation addresses
use the same hexadecimal text format as other snapshot addresses. A value is
usable only when its validity bit is set:

| Field | Bit | Validity |
| --- | --- | --- |
| `state` | 1 | Every successful query |
| `protect` | 2 | Committed regions |
| `type` | 4 | Committed or reserved regions |
| `allocation_base` | 8 | Committed or reserved regions |
| `allocation_protect` | 16 | Committed or reserved, and nonzero |

Raw values are retained even when undefined. In particular, reserved `protect`
and the four non-state fields of free regions must not become algorithm inputs.
Zero `allocation_protect` denotes unavailable protection information. Unknown
state/type values are retained; unknown classifications use `kind: "Unknown"`.
Noncommitted regions have false readable/writable/executable flags and unknown
COW. See the [Win32 field contract](https://learn.microsoft.com/en-us/windows/win32/api/winnt/ns-winnt-memory_basic_information).

`region_query` contains `started_us,finished_us,errors`. Each error stores
`query_address,start,end,win32_code,reason`: a failed query location and an
unconfirmed selected interval `[start,end)`. The collector walks forward from
address zero to preserve full boundaries (including free-region prefixes).
On a query failure or invalid returned boundary it stops enumeration, keeps
confirmed regions and records all remaining selected intervals as gaps. It
does not infer boundaries by skipping pages. Cancellation and target exit abort
the current frame. Metadata observations and subsequent byte reads are separate
live observation intervals, not an atomic process snapshot.

`region_metadata_complete` is true when every resolved selection has region
coverage, false for query gaps/unsupported queries/unresolved selections, and
absent or null for uncollected metadata (legacy frames and exact pools).
Undefined fields prescribed by Win32 do not make a successful query incomplete.
`capture_complete` continues to describe bytes only. Overall capture completeness
requires all applicable discovery, byte and metadata completeness flags.
Readers never infer native fields for legacy frames.

Rust `window_regions(frame,address,length)` and Python's identically named method
return full intersecting regions, clipped `region_query_errors` and nullable
`region_metadata_complete`. V3 window/range JSONL exports add those three fields
to sample and block rows. CSV adds the same columns, with arrays encoded as JSON
inside CSV cells. Older versions retain their export shape. Verification checks
region order/bounds, field validity, query times, exact coverage by regions or
explicit gaps, and completeness. Existing 16 MiB metadata limits still apply;
oversized metadata fails publication rather than being truncated.

All binary integers and values are little-endian. JSON is UTF-8. Text addresses
are `0x` followed by 16 hexadecimal digits. Timestamps ending `_us` are Unix UTC
microseconds. Process creation time is the unmodified Windows FILETIME count
(100 ns since 1601), used as an identity rather than a Unix timestamp.

```
capture.cersnap/
  .writer.lock
  manifest.json
  frame-00000000-pending-<unique>/
    frame.json
    selection.bin       # fixed initial set, or rediscovered window/range set
    sources.jsonl       # CT/file identity and expression metadata
    discovery.bin       # actual seed scan samples, where applicable
    scan-blocks.jsonl    # original scan read intervals, where applicable
    source-input.jsonl  # exact copied external input, where applicable
    pool.bin            # exact-pool only
    reads.jsonl         # fixed pool read batches; empty for dynamic pools
    blocks.jsonl        # windows/regions only
    data.bin            # windows/regions only
    valid.bin           # windows/regions only
```

The manifest stores `version`, `tool_version`, process `identity`, complete
`request` and an ordered `frames` array. Each reference contains a single-component
directory name and SHA-256 of `frame.json`. Readers only consume referenced frames.
An empty series cannot normally be published; temporary/orphan directories are
ignored. Symbolic member paths, traversal and absolute member paths are rejected.

Frame metadata stores its zero-based index, mode and sampling policy, scheduled/
actual time ranges, overrun, resource limits, scan metadata, module/region lists,
source hash, skipped entries, statistics and a list of payload files with exact
byte lengths and lowercase SHA-256. Persisted JSON metadata and source/block
JSONL rows are bounded at 16 MiB. Exported sample and diff rows can be larger
because they include expanded raw bytes, validity and formatted values.
Unknown versions are rejected. Resource fields belong to each frame;
source selection for a fixed frame is always in frame zero.

## Binary layouts

`selection.bin` consists of sorted 48-byte records, with no header or padding:

| Offset | Type | Meaning |
| --- | --- | --- |
| 0 | u64 | Resolved candidate address (or range base) |
| 8 | u64 | Value type code |
| 16 | u64 | Value width in bytes |
| 24 | u64 | Byte offset in `sources.jsonl`, or `UINT64_MAX` for implicit scan source |
| 32 | u64 | Window/range start |
| 40 | u64 | Window/range length |

Sort order is lexicographic by these fields, starting with the candidate address.
Window `before` is constant per request, so this also orders window starts.
An unresolved CT/file address uses `UINT64_MAX` for address and start, zero window
length and an explicit source error. Its typed value is invalid. Region selections
describe entire selected spans; the `width` field is not used as a typed scalar.

Type codes 0..12 are `u8,i8,u16,i16,u32,i32,u64,i64,f32,f64,utf8,utf16,bytes`.
Numeric widths must match type; other widths are positive byte counts. UTF-16 is
little-endian. Invalid UTF text can be displayed with replacements, but raw bytes
are never modified.

`pool.bin` contains tightly packed fixed-width records, deriving width `W` and
type from `frame.scan`: address u64, `W` actual bytes, `ceil(W/8)` validity bytes,
then one match-state byte. State 0 means unreadable, 1 means valid/nonmatching,
2 means valid/matching. Addresses are strictly increasing. No window payload is
required. Dynamic exact frames retain no selection/discovery file: every record
comes directly from the current scan and has state 2. Fixed frame zero keeps the
seed selection and scan bytes; later frames only add sampled pool data and times.

`discovery.bin` is a stream of `(u64 address, W original bytes)` pairs with the
scan's immutable type/query/options/start/end times. These are historical scan
observations, distinct from subsequent pool/window rereads.
An exported pool source's `sampled_us` is the end of its scan/frame observation
interval, not an assertion of an instantaneous sample; use the recorded scan or
read-block intervals for temporal analysis. `scan-blocks.jsonl`
lists each actual scan block with base, read length, time range and unreadable
body-byte count. Read lengths can include cross-block lookahead. `reads.jsonl`
lists fixed-pool reread batches with base, length and start/end times; batches can
include small gaps between candidates that are not retained as pool samples.

`blocks.jsonl` describes windows/regions as disjoint ordered address spans, each
at most `chunk_size`: `base,length,data_offset,valid_offset,started_us,finished_us`.
Payload offsets are contiguous in their respective files. `data.bin` concatenates
raw bytes; `valid.bin` concatenates each block's bitmap. Bit `i % 8` (least
significant first) of bitmap byte `i / 8` marks payload byte `i`. Unused high bits
of the last byte must be zero. Invalid payload bytes are zero-filled storage
placeholders, not observations. An unreadable hole stays in its selected block.

`sources.jsonl` records `key,expression,label,error`. Keys are `ct:<10-digit ID>`,
`file:<explicit ID>`, or `row:<16-digit ordinal>`; implicit scan keys combine
address and type. CT expressions retain their offsets. Multiple source records
can map to the same captured bytes. Window consumers join selection ranges to
blocks by absolute address; they must not assume one block per candidate.

## Publication and validation

A writer holds an OS lock for the sequence. It builds a frame in `.pending-*`,
flushes payloads, hashes their bytes, writes/flushed frame metadata and renames
the staging directory to a unique final name. It then writes and flushes a
temporary manifest and atomically replaces `manifest.json`. The immutable final
directory can be orphaned if the last step fails; the old manifest remains valid.
An interrupted frame is not appended. A subsequent writer may append with a new
unique directory. Orphans are intentionally retained for diagnosis, not reclaimed
by the reader. Do not edit committed files in place.

Rust verification checks member hashes/lengths, required manifests, record sizes,
type widths, address ordering, window bounds, block offsets, bitmap padding and
record/byte statistics. Export and diff CLI commands verify before consuming.
Python verifies the same payload hashes and core record/block invariants. Neither
reader attaches to a target. Open/iteration alone does not pre-hash every payload;
call `verify` when complete corruption checking is required.

`discovery_complete` says whether all configured candidates could be discovered;
`capture_complete` says whether the selected sample bytes could be read. Pool
record counts, valid record counts and currently matching counts are independent.
Region record counts are payload block counts. `file_bytes` counts payloads only;
manifest/frame JSON and filesystem allocation rounding are additional. Publishing
time counts payload flushing and hashing, before final metadata/rename; outer
capture timing includes publication. See [capture usage](snapshots.md) for diff
semantics and [performance measurements](snapshot-benchmark.md) for resource data.
