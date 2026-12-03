# Phase 6: native region metadata for sampling

Phase 6 adds full region boundaries and raw Win32 attributes to candidate-window
sampling and a read-only DLL query. New captures use snapshot V3. V1/V2 data stays
readable and appendable without adding attributes that were never observed.

## Capture and inspect

Use the existing snapshot commands and source choices. No metadata flag is needed:

```text
snapshot capture windows.cersnap --mode candidate-windows --source current-scan --before 16 --after 32
snapshot info windows.cersnap --frame 0
snapshot export windows.cersnap --frame 0 --format jsonl --output windows.jsonl
```

The regions array contains every full region intersecting the requested windows,
including regions with unreadable bytes. A single window can intersect several
regions and several windows can share a region. Fixed sampling keeps the initial
addresses but queries their current state/protection/allocation on every frame.
Memory-regions captures use the same per-frame observations.

Use `win32.valid_fields` before consuming `state,protect,type,allocation_base` or
`allocation_protect`. The raw values and protection modifiers are never masked
away in storage. Reserved protection is undefined; free regions only have valid
state. See the [format contract](snapshot-format.md#region-observations-v3).

Byte validity and metadata validity are independent. Query failures retain known
regions, explicitly mark the remaining selected intervals as gaps and make
`region_metadata_complete` false. Samples may still be readable. `complete` also
accounts for metadata failures. Cancellation and process exit prevent publication
of the unfinished frame. Query and read timestamps describe different intervals;
the target may change between them.

## Read-only native API

The existing CER V3 control callback accepts request version 1:

```json
{"operation":"regions-query","ranges":[{"start":"0x1000","end":"0x4000"}]}
```

Ranges are half-open; integer addresses are accepted too. Batch requests are
sorted and share a single forward walk. Empty batches return a complete empty
result. Invalid ranges, address overflow and addresses beyond the target pointer
width are rejected. Responses contain `regions,started_us,finished_us,errors,
complete`. Region bases/sizes use the existing core u64 representation; query
addresses and allocation bases are hexadecimal strings. Each region includes
the same raw fields and validity rules as the snapshot model.

A normal query failure returns a readable response with `complete: false` and
the original Win32 error when available. Cancellation/exit use the existing CER
status codes. The callback does not read payload bytes, change page protection,
allocate target memory or load additional target code. A query observes all
memory states; existing `regions` enumeration remains committed-region-only.

```cpp
auto response = cer::query_regions(api, {{start, end}, {other_start, other_end}});
cer::log(api.base.base, response);
```

The helper closes the response handle without replaying the query. The existing
16 MiB request and 64 MiB response limits apply, with a 16 MiB region metadata
budget. API table layouts stay 112/120/152 bytes for CER V1/V2/V3. The
[DLL example](../examples/dll/regions.cpp) is packaged as `regions.dll`; register
`fixture_region_start` and `fixture_region_end` before invoking it.

## Offline Python

```python
from cer_snapshot import Dataset

dataset = Dataset("windows.cersnap")
dataset.verify()
for sample in dataset.iter_samples(0):
    observation = dataset.window_regions(
        0, int(sample["window_start"], 16), sample["window_length"])
    if observation["region_metadata_complete"] is True:
        for region in observation["regions"]:
            raw = region["win32"]
            if raw["valid_fields"] & 8:
                print(region["base"], raw["allocation_base"])
```

Legacy queries return a nullable completeness value and no inferred native
attributes. The [Python example](../examples/python/regions.py) prints observations
for the first 100 candidates. All offline tools operate without a target process.

## Verification

Core mock tests exercise full boundaries, overlapping/cross-region windows,
unknown/undefined fields, query gaps, cancellation, x86 limits, per-frame changes,
legacy append and exports. `scripts/test_snapshot_regions.py` constructs offline
fixtures and rejects rehashed structural corruption; set `CER_TEST_READER` to a
newly built `cer.exe` to test the same fixtures with the Rust reader.

Only GitHub-hosted Windows acceptance runs native DLLs. After building the x86
fixture and `scripts/build-phase4-dlls.ps1`, run `scripts/verify-phase6.ps1` for
each Lua backend. Four tests cover x64/WOW64 fixed/rediscover captures through
protect, decommit and release, plus inproc/isolated DLL queries for both target
widths and injected queries for x64. The data-only `--region-fixture` owns its
virtual allocations and never executes generated code. Logs and JSON evidence
under `target/phase6` bind the result to the source SHA, CI run and backend.
The existing cross-language script compares V3 sample region fields as well.
