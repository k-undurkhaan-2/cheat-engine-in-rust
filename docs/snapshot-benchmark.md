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

`peak_temporary_excess_bytes` is the maximum observed total capture storage minus
the final dataset size, clamped to zero. It measures extra capacity above the final
dataset, not the sum or peak size of temporary files alone. Staged frame payloads,
scan generations and sort runs are included in `peak_disk_bytes`; a zero excess
does not mean that no temporary files were created. The single-frame publication
renames its staged payload without copying it.

The script checkpoints JSON after each successful sample and produces a flat CSV
on completion. Reports include source revision, dirty state, executable SHA-256,
hardware/OS identifiers, seed, resource settings and all individual measurements.
Measurements are local observations, not performance guarantees.

## Recorded run: 2026-11-29

The full matrix completed from 20:20 to 21:09 China Standard Time: **90 samples**,
comprising 54 snapshot captures and 36 original scan controls. Each of the 30
size/scenario groups has three repetitions. All captures reported complete frames;
all scan controls reported complete scans with zero unreadable bytes. JSON and CSV
sample counts were checked against the expected matrix.

- Raw [JSON](benchmarks/phase-2-2026-11-29.json) and
  [CSV](benchmarks/phase-2-2026-11-29.csv).
- Measured source: `6423b9df31e3717022183ab05aa9a072b9763d4b`, clean when the
  benchmark started. Subsequent branch changes affect offline diff alignment,
  conformance checks and analysis examples; the measured scanner, collector,
  verifier and exporter paths are unchanged.
- Release executable SHA-256:
  `d9d9361f3bf133d220cf1c49d2c38a8fe53a632d343055f19c200c9eda31e933`.
- Rust 1.100.1, Windows 11 build 22631, Intel Core i5-12500, 12 logical CPUs,
  8,262,488,064 bytes of physical RAM (about 7.7 GiB).
- Target/output volume: D:, WDC WD10EZEX-60WN4A2 SATA HDD, approximately 1 TB.
- Four workers, 256 MiB buffer budget, 1 MiB chunks, fixed seed
  `5eedcafef00d1234`. The OS file cache was not flushed. No concurrent project
  builds or test runs were started during the matrix.

The 64/256/1024 MiB snapshot fixtures contain 1,024/4,096/16,384 selected addresses.
The two pool policies have different first-frame storage needs: fixed pools retain
their seed index, source mapping and original discovery samples for later appends;
rediscovered pools retain the current compact address/value records and scan times.

### Wall time

All entries are medians of three samples, in seconds. Discovery includes source
resolution and index preparation; sampling includes payload construction. Flush/hash
is the payload publication phase, before final frame/manifest publication. Capture
is the end-to-end call including that remaining overhead. Independent phase medians
must not be added to derive the capture median.

| MiB | Mode / policy | Discovery | Sampling | Flush/hash | Capture | Verify | JSONL export |
| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 64 | exact-pool / fixed | 0.053 | 0.009 | 0.200 | 0.355 | 0.004 | 0.057 |
| 64 | exact-pool / rediscover | 0.046 | 0.002 | 0.080 | 0.212 | 0.003 | 0.062 |
| 64 | candidate-windows / fixed | 0.048 | 0.029 | 0.248 | 0.430 | 0.033 | 0.100 |
| 64 | candidate-windows / rediscover | 0.053 | 0.030 | 0.236 | 0.415 | 0.032 | 0.098 |
| 64 | memory-regions / fixed | 0.009 | 0.370 | 0.761 | 1.194 | 0.535 | 4.361 |
| 64 | memory-regions / rediscover | 0.011 | 0.407 | 0.733 | 1.253 | 0.536 | 4.190 |
| 256 | exact-pool / fixed | 0.146 | 0.028 | 0.237 | 0.540 | 0.009 | 0.099 |
| 256 | exact-pool / rediscover | 0.144 | 0.002 | 0.089 | 0.344 | 0.007 | 0.093 |
| 256 | candidate-windows / fixed | 0.162 | 0.078 | 0.319 | 0.621 | 0.149 | 0.270 |
| 256 | candidate-windows / rediscover | 0.145 | 0.073 | 0.304 | 0.601 | 0.135 | 0.295 |
| 256 | memory-regions / fixed | 0.010 | 2.525 | 0.809 | 3.388 | 2.250 | 23.018 |
| 256 | memory-regions / rediscover | 0.014 | 2.293 | 1.112 | 3.479 | 2.301 | 24.635 |
| 1024 | exact-pool / fixed | 0.789 | 0.086 | 0.370 | 1.471 | 0.032 | 0.272 |
| 1024 | exact-pool / rediscover | 0.540 | 0.017 | 0.114 | 0.781 | 0.024 | 0.202 |
| 1024 | candidate-windows / fixed | 1.043 | 0.410 | 0.435 | 2.028 | 0.473 | 0.810 |
| 1024 | candidate-windows / rediscover | 1.714 | 0.263 | 0.333 | 2.980 | 0.502 | 0.821 |
| 1024 | memory-regions / fixed | 0.021 | 12.880 | 13.260 | 26.290 | 33.921 | 113.041 |
| 1024 | memory-regions / rediscover | 0.134 | 18.864 | 12.188 | 32.543 | 49.594 | 92.457 |

The largest cases show substantial wall-time variability on this host. For 1 GiB,
rediscovered exact-pool capture ranged from 0.717 to 4.515 seconds. Fixed-region
capture ranged from 24.685 to 33.324 seconds and rediscovered-region capture from
25.051 to 40.006 seconds. Region JSONL export ranged from 79.618 to 157.603 seconds
across the two policies. Low measured CPU time relative to wall time is consistent
with waiting for storage/page activity; this run does not isolate each source of
waiting or establish a throughput guarantee.

### CPU, memory reads and disk

CPU columns are median process CPU seconds across all threads. Working set and
temporary excess are maxima across the three runs. Read, final and export sizes
are medians in MiB (1,048,576 bytes). Windows CPU accounting has finite resolution;
`0.000` does not establish that no CPU work occurred. Peak working set includes
verification/export but excludes the separately running target.

| MiB | Mode / policy | Capture CPU s | Export CPU s | Read MiB | Peak WS MiB | Final MiB | Peak excess MiB | Export MiB |
| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 64 | exact-pool / fixed | 0.047 | 0.000 | 64.004 | 9.633 | 0.184 | 0.000 | 0.413 |
| 64 | exact-pool / rediscover | 0.047 | 0.000 | 64.000 | 9.605 | 0.025 | 0.088 | 0.306 |
| 64 | candidate-windows / fixed | 0.016 | 0.016 | 64.063 | 9.621 | 0.280 | 0.000 | 1.135 |
| 64 | candidate-windows / rediscover | 0.047 | 0.016 | 64.063 | 9.641 | 0.280 | 0.000 | 1.135 |
| 64 | memory-regions / fixed | 0.047 | 0.125 | 64.000 | 19.617 | 72.013 | 0.000 | 384.024 |
| 64 | memory-regions / rediscover | 0.031 | 0.219 | 64.000 | 19.602 | 72.013 | 0.000 | 384.024 |
| 256 | exact-pool / fixed | 0.125 | 0.000 | 256.016 | 9.691 | 0.723 | 0.000 | 1.652 |
| 256 | exact-pool / rediscover | 0.328 | 0.000 | 256.001 | 9.703 | 0.090 | 0.176 | 1.223 |
| 256 | candidate-windows / fixed | 0.281 | 0.047 | 256.251 | 9.719 | 1.115 | 0.000 | 4.548 |
| 256 | candidate-windows / rediscover | 0.266 | 0.031 | 256.251 | 9.703 | 1.115 | 0.000 | 4.548 |
| 256 | memory-regions / fixed | 0.250 | 0.391 | 256.000 | 19.609 | 288.041 | 0.000 | 1536.098 |
| 256 | memory-regions / rediscover | 0.266 | 0.438 | 256.000 | 19.617 | 288.041 | 0.000 | 1536.098 |
| 1024 | exact-pool / fixed | 1.219 | 0.031 | 1024.065 | 9.871 | 2.880 | 0.000 | 6.609 |
| 1024 | exact-pool / rediscover | 1.281 | 0.031 | 1024.003 | 10.027 | 0.348 | 1.465 | 4.891 |
| 1024 | candidate-windows / fixed | 1.094 | 0.203 | 1025.003 | 10.047 | 4.460 | 0.000 | 18.205 |
| 1024 | candidate-windows / rediscover | 0.875 | 0.219 | 1025.003 | 9.922 | 4.460 | 0.000 | 18.205 |
| 1024 | memory-regions / fixed | 1.016 | 1.625 | 1024.000 | 19.488 | 1152.156 | 0.000 | 6144.394 |
| 1024 | memory-regions / rediscover | 0.797 | 2.000 | 1024.000 | 18.934 | 1152.156 | 0.000 | 6144.394 |

Attempted and transferred read bytes were equal in every snapshot sample. Sparse
scan lookahead explains the small amount above the selected scan size; fixed pools
add a value reread and windows add their 64-byte payload reads. Dynamic exact pools
do not reread matched addresses for export. Final region storage is about 1.125
times the source size (raw payload plus packed validity). The JSONL exporter carries
hex bytes, per-byte validity and an auxiliary formatted value, so region export is
about six times the source size. Consumers that need compact input should stream
the binary dataset with the Rust/Python reader instead of materializing JSONL.

### Original scan controls

The unchanged benchmark scenarios were rerun with the same sizes, repeat count and
worker setting. Times/CPU/final storage are medians; working set and peak snapshot
storage are maxima. The exact control finds one value, so its 12-byte internal
snapshot rounds to zero MiB below. Changed-scan peaks include the preceding unknown
generation and the new generation.

| MiB | Control | Scan s | CPU s | Peak WS MiB | Final snapshot MiB | Peak snapshot MiB |
| ---: | --- | ---: | ---: | ---: | ---: | ---: |
| 64 | exact | 0.032 | 0.016 | 9.367 | 0.000 | 0.000 |
| 64 | unknown | 0.373 | 0.000 | 9.387 | 72.000 | 72.000 |
| 64 | changed | 0.104 | 0.109 | 14.137 | 0.188 | 72.188 |
| 64 | dense | 0.285 | 0.125 | 9.426 | 72.000 | 72.000 |
| 256 | exact | 0.115 | 0.281 | 9.414 | 0.000 | 0.000 |
| 256 | unknown | 4.270 | 0.047 | 9.449 | 288.001 | 288.001 |
| 256 | changed | 4.697 | 0.172 | 14.266 | 0.750 | 288.751 |
| 256 | dense | 2.673 | 0.281 | 9.445 | 288.000 | 288.000 |
| 1024 | exact | 0.481 | 1.156 | 9.621 | 0.000 | 0.000 |
| 1024 | unknown | 15.177 | 0.328 | 9.648 | 1152.003 | 1152.003 |
| 1024 | changed | 26.880 | 0.547 | 14.488 | 3.000 | 1155.003 |
| 1024 | dense | 17.103 | 1.578 | 9.668 | 1152.000 | 1152.000 |

For context, the earlier same-host [64 MiB controls at revision
40489ab](benchmarks/scan-optimization-2026-11-29/packed-after-controls.json)
had median unknown/changed/dense times of 0.164/0.066/0.119 seconds, compared with
0.373/0.104/0.285 here. These wall times are slower in this run. Cache and memory
pressure were not normalized between the historical run and this matrix, so the
comparison cannot isolate a code-level performance regression or improvement.
The raw reports retain both CPU and wall measurements for further controlled
investigation; no performance equivalence to the earlier run is claimed.
