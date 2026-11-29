# Performance methodology

The [scan optimization report](scan-optimization.md) records the subsequent
exact-f32 comparison, including all intermediate and final samples. On this
host the 1 GiB median changed from 17.433 to 1.365 seconds after adaptive sparse
snapshots and buffered worker files; read-latency variation remains visible.

Normal scan results include `worker_timings`: read, match, and snapshot I/O wall
seconds summed across workers. These phases help locate bottlenecks; concurrent
workers overlap, so their sum is not the end-to-end `elapsed_seconds` and is not
CPU time. The diagnostic worker also accepts `--scenario exact-f32`, which seeds
one `100.0f` value per 64 KiB before timing an exact f32 scan.

For the focused float workload, run `scripts/measure-scans.ps1` from the repository
root after a Release build. It accepts `-Executable`, `-Label`, `-SizesMiB`,
`-Scenarios`, `-Repeats`, `-Workers`, and `-Output`, and writes JSON and CSV. When
measuring a preserved binary from an older build, pass its known commit through
`-SourceRevision`; the report separately records the current checkout and the
executable SHA-256. Run measurements serially, without a concurrent build or test
suite. Preparation, including writing the seeded float values, is excluded.

Build all workspace binaries in Release mode and run the command in the README.
The standard matrix uses 64 MiB, 256 MiB, and 1 GiB datasets, three repetitions,
and four scan scenarios: exact u32 value lookup, unknown initial u32 values,
changed u32 values following a deterministic mutation, and a dense zero-byte
search. Data comes from a fixed xorshift seed (`5eedcafef00d1234`); the dense case
is zero-filled except for the fixture's documented test values.

Each sample runs in a fresh scanner process and starts a fresh target. Target
allocation and initialization are outside the measured scan interval. The
changed-value scenario prepares its unknown baseline before timing the rescan.
The result includes wall time, throughput, process CPU seconds, peak working set,
private committed memory at completion, final and peak snapshot bytes, result count, and read
completeness. Peak working set covers process lifetime, so a changed-scan sample
includes preparation's peak. Windows filesystem caching is not included in the
scanner's buffer budget. The target's memory is separate from scanner memory.
Snapshot sizes count logical file bytes, excluding filesystem allocation rounding
and directory metadata; peak size includes both old and staged generations.
Benchmark snapshots use `target/benchmark-snapshots` under the working directory,
recorded in each sample, and are removed when that sample ends. Allow at least
2.3 GiB of temporary space for the standard 1 GiB rescan workload.

The native matrix runs one compiled plugin in both execution modes. It measures
scalar reads and batches of 16 and 256 reads, reports their internal loop timings,
and separately records compilation/cache lookup, startup, and whole-run wall time.
Startup runs from parent dispatch to the first instruction of the benchmark
entry function, using the machine-wide Windows performance counter in both
processes. It includes DLL loading and, in isolated mode, process creation and
bootstrap. Whole-run time also includes log collection and host cleanup.
Independent-host reports also include worker CPU and memory; parent CPU/memory
alone must not be interpreted as the total independent-mode cost. Batch calls
currently amortize the ABI boundary while preserving one OS read per request;
they do not coalesce noncontiguous addresses into a single OS operation.
The main CSV contains sample/resource metrics; the additional `.calls.csv`
contains scalar/batch durations, time per ABI call, and time per individual read.

Measurements describe this host and workload. There is no CE comparison or
universal speedup claim. Correctness is tested separately against a simple
reference scanner and actual x64/x86 fixture processes. Filesystem caches are
not flushed between repetitions, and CPU affinity is not pinned. A fresh scanner
process is not a claim of cold filesystem caches.

## First baseline: 2026-11-29

The 42 samples below were collected from clean source revision
`9e0c5e6e6846b985a64dcf7d6426d63e144473c4`, finishing at
2026-11-29 03:32:18 +08:00. The native samples use Release DLLs. Machine details:

- Windows 11 Home 23H2 x64, build 22631.6199.
- Intel Core i5-12500, 6 physical cores / 12 logical processors; approximately
  7.70 GiB of OS-visible physical memory.
- Snapshot volume: `D:`, WDC WD10EZEX-60WN4A2 SATA hard disk. This is a rotating
  disk baseline, not an SSD baseline.
- Rust `1.100.1 (20ddd0171 2026-11-25)`, edition 2024, x64 MSVC ABI;
  MSVC 2022 compiler 19.44.35228, toolset 14.44.35207, Windows SDK 10.0.26100.0.
- Four scan workers, 1 MiB blocks, 256 MiB worker-buffer budget; numeric
  alignment 4, dense-byte alignment 1; three repetitions per case.

The unmodified [JSON report](benchmarks/windows-i5-12500-2026-11-29.json),
[sample CSV](benchmarks/windows-i5-12500-2026-11-29.csv), and
[native-call CSV](benchmarks/windows-i5-12500-2026-11-29.calls.csv) contain every
sample, compiler/cache details, resource counters, and parameters. CSV `null`
fields mean that a metric does not apply to that sample. The JSON SHA-256 is
`50ca2cbce3821e670284e5f78ab87526d50c23535fd7c4cb9494d2cf2ba0343a`.

### Scan timing

Time, throughput, and CPU figures are medians of three samples. Ranges show
minimum and maximum wall time; CPU seconds sum process user and kernel time.
The changed scan excludes preparation of its unknown-value baseline.

| MiB | Scenario | Median seconds | Min-max seconds | MiB/s | CPU seconds |
| ---: | --- | ---: | ---: | ---: | ---: |
| 64 | Exact u32 | 0.411 | 0.267-0.526 | 155.82 | 0.0625 |
| 64 | Unknown u32 | 0.424 | 0.390-0.489 | 150.80 | 0.0469 |
| 64 | Changed u32 | 0.818 | 0.574-0.875 | 78.20 | 0.0469 |
| 64 | Dense u8 | 0.205 | 0.174-0.344 | 311.88 | 0.1563 |
| 256 | Exact u32 | 3.115 | 2.807-4.509 | 82.19 | 0.2656 |
| 256 | Unknown u32 | 3.248 | 2.739-3.274 | 78.82 | 0.4531 |
| 256 | Changed u32 | 8.053 | 7.929-10.204 | 31.79 | 0.2188 |
| 256 | Dense u8 | 2.664 | 2.578-2.882 | 96.11 | 0.5781 |
| 1024 | Exact u32 | 18.771 | 16.091-19.311 | 54.55 | 0.7969 |
| 1024 | Unknown u32 | 17.336 | 16.786-18.789 | 59.07 | 3.3750 |
| 1024 | Changed u32 | 37.336 | 33.900-47.072 | 27.43 | 1.2969 |
| 1024 | Dense u8 | 15.051 | 14.956-19.633 | 68.03 | 3.3438 |

All 36 scan samples report `complete: true` and zero unreadable bytes. Result
counts were identical across repetitions: one exact match, one unknown candidate
per four bytes, one changed candidate per 4096 bytes, and `dataset_bytes - 29`
dense matches. The 1 GiB dense case retained 1,073,741,795 candidates without
materializing an address vector.

### Scan resources

These figures are the maximum observed for each dataset across all four
scenarios and repetitions. Private commit is sampled after worker buffers have
been released; it is **not** peak private commit. Peak working set includes
those buffers and, for rescans, the preparation scan. Neither measure includes
the separate target process or the system filesystem cache.

| Dataset MiB | Peak working set MiB | Private commit at completion MiB | Final snapshot MiB | Peak snapshots MiB |
| ---: | ---: | ---: | ---: | ---: |
| 64 | 17.80 | 1.89 | 72.0002 | 144.0004 |
| 256 | 17.79 | 1.91 | 288.0007 | 576.0015 |
| 1024 | 17.94 | 0.94 | 1152.0029 | 2304.0059 |

The scan snapshot directory was empty after the matrix completed. Native DLL
cache artifacts remain reusable under `target/native-cache` and are separate
from these temporary snapshot measurements.

### Native scripts

Both modes execute the same DLL. The figures below are medians of three fresh
worker samples. Each loop performs 10,000 reads for batch sizes 1 and 16, and
9,984 reads for batch size 256; normalization uses the actual read count. Call
timings include the SDK checks and Win32 reads, not just an empty ABI transition.

| Mode | Startup ms | Whole run ms | Scalar microseconds/read | Batch 16 microseconds/read | Batch 256 microseconds/read |
| --- | ---: | ---: | ---: | ---: | ---: |
| In-process | 2.211 | 23.895 | 0.755 | 0.562 | 0.578 |
| Isolated | 46.894 | 92.573 | 0.769 | 0.567 | 0.549 |

Median time per complete batch call is 8.995 / 147.872 microseconds for
in-process batches of 16 / 256, and 9.072 / 140.462 microseconds in isolated
mode. Isolated reads use the duplicated target handle directly.

The first compilation was a cache miss and took 6.425 seconds. The five cache
hits took 2.685-3.008 seconds, with a median of 2.834 seconds. These compilation
figures include MSVC environment discovery and dependency validation, and are
excluded from startup and whole-run timing. Parent peak working set reached
7.02 MiB in-process and 8.27 MiB isolated; the isolated host separately reached
4.11 MiB. Parent and worker peaks need not occur at the same instant. Raw reports
retain both CPU/commit counters; short native runs can fall below the observed
15.625 ms CPU accounting quantum and report zero CPU seconds.

### Interpretation and validation

Large scans on this host spend much more wall time than CPU time. The rescan
also reads an old snapshot and writes a complete new generation. Together with
the SATA hard disk, this makes snapshot I/O a useful next profiling target; the
baseline alone does not separate storage latency, caching, and scheduling.
It establishes an observed starting point, not a speed target or a CE speedup.

Before measurement, 10 core tests and 9 Windows integration tests passed,
including controlled x64/x86 processes, CT/Lua enable-disable behavior, frozen
value edits, both C++ modes, cache invalidation, and native failure handling.
Formatting, strict Clippy, and Release builds passed locally and in the
[Windows CI run](https://github.com/k-undurkhaan-2/cheat-engine-in-rust/actions/runs/46181004342).
