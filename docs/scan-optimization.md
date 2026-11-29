# Scan snapshot optimization: 2026-11-29

The exact-float workload below improved from a median of 17.433 seconds to
1.365 seconds at 1 GiB, with the same 16,384 results and no unreadable bytes.
The final snapshot shrank from 1,207,962,621 to 196,608 logical file bytes.
This compares two versions of CER on a deterministic fixture, not CER against
Cheat Engine or a guarantee for every live process.

## Changes and measurement conditions

The original scanner wrote every sampled byte and a candidate bitmap to disk,
even when only a few addresses matched. It also created one file per block.
The updated scanner selects the smaller representation for each block: actual
sampled bytes and a bitmap for dense results, or eight-byte offsets and sampled
values for sparse results. Empty blocks store no data. Each worker appends its
blocks to one buffered file, so four workers create at most four files per
generation. Aligned iteration and the full-read path avoid redundant per-byte
checks; reads that are partial still require validity tracking.

Measurements use the same Windows 11 / i5-12500 host, approximately 7.70 GiB of
physical RAM, and the `D:` SATA hard disk documented in the
[original baseline](benchmark.md#first-baseline-2026-11-29). The toolchain is Rust
1.100.1, x64 MSVC ABI, MSVC 2022 19.44.35228, and Windows SDK 10.0.26100.0.
All binaries are Release builds. Parameters are four workers, a 256 MiB buffer
budget, 1 MiB blocks, and four-byte numeric alignment. Float scans use numerical
equality with zero epsilon; they do not implement CE's Rounded (extreme) option.

The float fixture uses the fixed xorshift seed `5eedcafef00d1234` and places one
`100.0f` value every 64 KiB. The entire allocated range is scanned, with no
additional protection or module filters. Each sample creates a fresh worker and
target. Setup, seeding, process startup, and fixture teardown are outside the
reported scan interval. Each cell has three repetitions; all 54 scan samples
across the three revisions completed with zero unreadable bytes and the expected
result counts. Builds and tests did not run concurrently with these measurements.

The three measured source revisions are:

| Label | Source revision | Behavior |
| --- | --- | --- |
| Before | `add91a9c393927146a972a94b4b70c0df8741197` | Original snapshots with added phase instrumentation |
| Sparse | `77977440d38729ae8ae4801d64a946c25fd0415d` | Adaptive sparse/dense snapshots, one file per nonempty block |
| Packed | `40489ab495d685833db38625a45dd1dd6b618255` | Adaptive snapshots in buffered worker files |

Each report records the executable SHA-256, declared source revision, current
checkout revision, clean checkout state, and timestamps. The before executable
was preserved before optimization. The matrix ran in this order: before float,
sparse float, before controls, sparse controls, packed float, packed controls.
Filesystem caches were not flushed, CPU affinity was not pinned, and ordinary
desktop applications remained present. These conditions limit conclusions from
small differences and do not constitute a cold-cache benchmark.

## Exact f32 results

Times are medians of three samples. Speed ratios compare the before and packed
medians; they describe only this workload and host.

| Dataset MiB | Matches | Before seconds | Sparse seconds | Packed seconds | Before / packed |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 64 | 1,024 | 0.733 | 0.059 | 0.043 | 16.9x |
| 256 | 4,096 | 4.181 | 0.225 | 0.154 | 27.1x |
| 1024 | 16,384 | 17.433 | 2.413 | 1.365 | 12.8x |

| Dataset MiB | Before min-max seconds | Packed min-max seconds | Before snapshot bytes | Packed snapshot bytes |
| ---: | ---: | ---: | ---: | ---: |
| 64 | 0.250-0.889 | 0.041-0.047 | 75,497,661 | 12,288 |
| 256 | 4.004-4.206 | 0.150-0.155 | 301,990,653 | 49,152 |
| 1024 | 16.729-20.954 | 0.631-2.138 | 1,207,962,621 | 196,608 |

Snapshot bytes exclude filesystem allocation rounding and metadata. For f32,
each sparse result occupies twelve bytes: eight for its offset and four for its
actual value. Unknown-value scans and sufficiently dense results still require
full sampled data and bitmaps; the sparse storage reduction does not apply to
those workloads.

| Dataset MiB | Before median CPU seconds | Packed median CPU seconds | Before maximum peak working set MiB | Packed maximum peak working set MiB |
| ---: | ---: | ---: | ---: | ---: |
| 64 | 0.0938 | 0.0781 | 15.63 | 9.22 |
| 256 | 0.4219 | 0.4375 | 13.23 | 9.30 |
| 1024 | 1.2188 | 1.1563 | 12.70 | 9.61 |

The major wall-time improvement is consistent with eliminating snapshot I/O,
not a proportional reduction in measured process CPU time. CPU counters use
Windows process user/kernel accounting and have coarse resolution for short
samples. Working-set figures cover the scanner process, excluding the target
and system filesystem cache. Raw reports also retain private commit sampled at
completion; it is not peak private commit.

## Phase timing and remaining variance

For 1 GiB, median worker snapshot time fell from 51.805 seconds to 0.062 seconds;
median worker match time fell from 4.654 to 2.233 seconds. Worker times sum wall
time across concurrent threads, including waits, and are not CPU time or the
end-to-end duration. The final three samples show that the remaining variation
occurred predominantly during target reads:

| Packed sample | Scan seconds | Worker read seconds | Worker match seconds | Worker snapshot seconds |
| ---: | ---: | ---: | ---: | ---: |
| 1 | 0.631 | 0.120 | 2.233 | 0.062 |
| 2 | 2.138 | 6.201 | 2.175 | 0.061 |
| 3 | 1.365 | 3.034 | 2.239 | 0.076 |

A separate [host diagnostic](benchmarks/scan-optimization-2026-11-29/scan-host-pressure.json)
at 15:26:26 +08:00, during the validation rebuild between the sparse and packed
matrices, recorded 379 MiB available RAM, 28.37 GiB system commit, and 9,043 pages
read into memory per second. This demonstrates pressure on the shared host at
that time; it is not a per-sample paging measurement and cannot establish the
cause of each individual outlier. Resident target pages, other desktop activity,
and storage conditions remain relevant to live-process read latency.

The intermediate sparse version still took 1.600-4.651 seconds at 1 GiB. Its
slowest sample spent about 10.4 summed worker seconds in the snapshot phase despite
only 192 KiB of stored data. Keeping up to 1,024 small files motivated the packed
writer. The intermediate reports are retained alongside the final measurements.

## Dense and rescan controls

These controls use 64 MiB datasets and three repetitions. The changed scan first
captures unknown u32 values, mutates one value every 4096 bytes, and times the
rescan only. All result counts match across revisions.

| Scenario | Matches | Before median seconds | Sparse median seconds | Packed median seconds | Packed min-max seconds | Packed snapshot bytes |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Unknown u32 | 16,777,216 | 0.196 | 0.085 | 0.164 | 0.113-0.282 | 75,497,661 |
| Changed u32 | 16,384 | 0.315 | 0.075 | 0.066 | 0.039-0.119 | 196,608 |
| Dense zero u8 | 67,108,835 | 0.222 | 0.399 | 0.119 | 0.107-0.183 | 75,497,472 |

The intermediate dense regression and unknown-scan variation are visible rather
than omitted. These controls verify that dense storage remains bounded and that
the changed scan can transition to sparse storage. They do not establish a
speedup for every dataset size, density, or system load.

## Raw reports and reproduction

| Revision | Float reports | Control reports |
| --- | --- | --- |
| Before | [JSON](benchmarks/scan-optimization-2026-11-29/sparse-before-f32.json), [CSV](benchmarks/scan-optimization-2026-11-29/sparse-before-f32.csv) | [JSON](benchmarks/scan-optimization-2026-11-29/sparse-before-controls.json), [CSV](benchmarks/scan-optimization-2026-11-29/sparse-before-controls.csv) |
| Sparse | [JSON](benchmarks/scan-optimization-2026-11-29/sparse-after-f32.json), [CSV](benchmarks/scan-optimization-2026-11-29/sparse-after-f32.csv) | [JSON](benchmarks/scan-optimization-2026-11-29/sparse-after-controls.json), [CSV](benchmarks/scan-optimization-2026-11-29/sparse-after-controls.csv) |
| Packed | [JSON](benchmarks/scan-optimization-2026-11-29/packed-after-f32.json), [CSV](benchmarks/scan-optimization-2026-11-29/packed-after-f32.csv) | [JSON](benchmarks/scan-optimization-2026-11-29/packed-after-controls.json), [CSV](benchmarks/scan-optimization-2026-11-29/packed-after-controls.csv) |

From the repository root after a Release build:

```powershell
.\scripts\measure-scans.ps1 -Label 'float-current' -Output .\target\benchmarks\float-current.json
.\scripts\measure-scans.ps1 -Label 'controls-current' -SizesMiB @(64) -Scenarios @('unknown','changed','dense') -Output .\target\benchmarks\controls-current.json
```

To compare a preserved executable, pass `-Executable` and its known
`-SourceRevision`. Keep its matching `cer-test-target.exe` beside it. Run the
measurements serially after builds and tests finish. All temporary snapshot
directories were removed after these matrices completed.

Validation of the packed implementation passed formatting, strict workspace
Clippy, 17 core tests, 12 Windows integration tests, and the Release workspace
build. Coverage includes x64/x86 fixtures, both C++ modes, Lua and CT workflows,
all numeric types, sparse/dense transitions, mixed packed blocks, pagination,
cross-block values, signed zero and epsilon, partial reads, cancellation, and
previous-generation retention after I/O failure.
