# Performance methodology

Build all workspace binaries in Release mode and run the command in the README.
The standard matrix uses 64 MiB, 256 MiB, and 1 GiB datasets, three repetitions,
and four scan scenarios: exact i32/u32 value lookup, unknown initial u32 values,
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
reference scanner and actual x64/x86 fixture processes. The raw first baseline
will be checked into `docs/benchmarks/` after release validation, along with a
summary of medians and resource usage in this document.
