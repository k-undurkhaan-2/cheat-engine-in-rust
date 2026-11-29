# Snapshot performance measurement

Build Release binaries and run the fixed-seed matrix from the repository root:

```powershell
. .\scripts\env.ps1
cargo build --locked --workspace --release
python scripts/benchmark_snapshots.py --sizes 64,256,1024 --repeats 3 --output target/benchmarks/phase-2.json
```

The matrix runs all six mode/policy combinations and the original exact, unknown,
changed and dense scan controls. Every sample uses a fresh scanner process and a
fresh controlled target. Snapshot cases place one `u32` match every 64 KiB before
timing begins. Candidate windows retain 64 bytes per hit. Region cases retain the
entire selected allocation. Fixed and rediscovered cases collect a single frame;
fixed includes initial discovery followed by sampling, while dynamic exact pools
reuse discovery bytes. Multi-frame semantics are verified separately in tests.

The tool records discovery, sampling, payload flush/hash, overall capture,
verification and JSONL export wall time. Export writes and flushes a real file.
CPU time is measured independently for capture and export. Peak working set is
the fresh scanner's high water through export; it excludes the separate target.
Logical disk bytes are measured for the final dataset and exported file. Capture
peak disk is sampled every 10 ms, including temporary scan/sort data, and may miss
very short peaks; it excludes export. These values do not include filesystem
allocation rounding. OS file cache is outside the 256 MiB buffer budget.

The script checkpoints JSON after each successful sample and produces a flat CSV
on completion. Reports include source revision, dirty state, executable SHA-256,
hardware/OS identifiers, seed, resource settings and all individual measurements.
Measurements are local observations, not performance guarantees.
