# Clean-runner scan comparison

Baseline `4cf6246270ce5eccd7f640a8d5cd0abbf2b3ce4e`; current `dd417f0620fd7d4ed94a0e9d0b21a9f6efc0a9d9`. Run `46464492117`, attempt `1`. Executable hashes and every sample are retained in the adjacent JSON/CSV files.

Host: AMD EPYC 7763 64-Core Processor                , 4 logical processors; Windows-2025Server-10.0.26100-SP0. Usable physical memory 15.99 GiB, available before measurement 13.32 GiB. `rustc 1.100.1 (20ddd0171 2026-11-25)`.

Both release builds finish before measurement. Fixed seed, four workers, identical source sizes, fresh target/scanner processes, three repetitions per full-matrix cell, and no cache flush. Setup is excluded from scanner timing. Above-threshold elapsed cells and the 1 GiB floating-point CPU control run in alternating old/new pairs. Remaining elapsed flags receive nine further pairs. CPU is process CPU; matching time is summed worker wall time. This separates measurement from attribution and does not turn a timing flag into a code-regression conclusion.

Latest elapsed flags above 10%: **none**. Latest matching-phase flags above 10%: **none**.

## Latest evidence per cell

| Scenario | MiB | Evidence | Repeats/side | Before/after elapsed s | Change | Before/after CPU s | Before/after matching s |
| --- | ---: | --- | ---: | ---: | ---: | ---: | ---: |
| exact | 64 | full matrix | 3 / 3 | 0.0681 / 0.0446 | -34.5% | 0.2812 / 0.1719 | 0.2525 / 0.1477 |
| exact-f32 | 64 | full matrix | 3 / 3 | 0.0912 / 0.0640 | -29.8% | 0.3594 / 0.2188 | 0.3291 / 0.2151 |
| unknown | 64 | full matrix | 3 / 3 | 0.0637 / 0.0445 | -30.0% | 0.2188 / 0.1875 | 0.1827 / 0.1253 |
| changed | 64 | full matrix | 3 / 3 | 0.0983 / 0.0953 | -3.0% | 0.3594 / 0.3594 | 0.3264 / 0.3069 |
| dense | 64 | full matrix | 3 / 3 | 0.3399 / 0.1558 | -54.2% | 1.2031 / 0.6250 | 1.2609 / 0.5573 |
| exact | 256 | full matrix | 3 / 3 | 0.2985 / 0.1651 | -44.7% | 1.0469 / 0.6250 | 1.1407 / 0.6072 |
| exact-f32 | 256 | full matrix | 3 / 3 | 0.3538 / 0.2420 | -31.6% | 1.3594 / 0.9062 | 1.3402 / 0.8913 |
| unknown | 256 | full matrix | 3 / 3 | 0.2202 / 0.1743 | -20.9% | 0.8750 / 0.6406 | 0.7125 / 0.5094 |
| changed | 256 | full matrix | 3 / 3 | 0.3523 / 0.3853 | +9.4% | 1.3438 / 1.3281 | 1.2569 / 1.3421 |
| dense | 256 | full matrix | 3 / 3 | 1.2321 / 0.6765 | -45.1% | 4.6406 / 2.3438 | 4.7164 / 2.4646 |
| exact | 1024 | full matrix | 3 / 3 | 1.0739 / 0.7352 | -31.5% | 4.0938 / 2.5469 | 4.1145 / 2.7561 |
| exact-f32 | 1024 | paired | 3 / 3 | 1.9119 / 0.9524 | -50.2% | 5.4062 / 3.5938 | 7.2550 / 3.5207 |
| unknown | 1024 | full matrix | 3 / 3 | 0.8829 / 0.6755 | -23.5% | 3.4062 / 2.5781 | 2.9132 / 2.0310 |
| changed | 1024 | full matrix | 3 / 3 | 1.3825 / 1.3870 | +0.3% | 5.4375 / 5.3438 | 4.9923 / 5.0376 |
| dense | 1024 | full matrix | 3 / 3 | 4.8342 / 2.4689 | -48.9% | 18.6875 / 9.5625 | 18.5593 / 9.0841 |

## Full-matrix resource envelope

Maximum peaks across three repetitions. Selected bytes describe logical scan coverage; source overlap/retries are not counted in this legacy counter. Peak working set includes setup and is not the buffer-budget value.

| Scenario | MiB | Before/after peak process MiB | Before/after peak files MiB | Selected bytes |
| --- | ---: | ---: | ---: | ---: |
| exact | 64 | 10.2 / 10.5 | 0.0 / 0.0 | 67108864 |
| exact-f32 | 64 | 9.8 / 10.3 | 0.0 / 0.0 | 67108864 |
| unknown | 64 | 9.8 / 10.2 | 72.0 / 72.0 | 67108864 |
| changed | 64 | 14.6 / 14.9 | 72.2 / 72.2 | 67108864 |
| dense | 64 | 9.8 / 10.2 | 72.0 / 72.0 | 67108864 |
| exact | 256 | 9.8 / 10.2 | 0.0 / 0.0 | 268435456 |
| exact-f32 | 256 | 9.9 / 10.3 | 0.0 / 0.0 | 268435456 |
| unknown | 256 | 9.8 / 10.2 | 288.0 / 288.0 | 268435456 |
| changed | 256 | 14.7 / 15.1 | 288.8 / 288.8 | 268435456 |
| dense | 256 | 9.8 / 10.3 | 288.0 / 288.0 | 268435456 |
| exact | 1024 | 10.1 / 10.5 | 0.0 / 0.0 | 1073741824 |
| exact-f32 | 1024 | 10.2 / 10.7 | 0.2 / 0.2 | 1073741824 |
| unknown | 1024 | 10.1 / 10.5 | 1152.0 / 1152.0 | 1073741824 |
| changed | 1024 | 15.0 / 15.3 | 1155.0 / 1155.0 | 1073741824 |
| dense | 1024 | 10.1 / 10.5 | 1152.0 / 1152.0 | 1073741824 |

## Retained measurements

- [Baseline matrix](before.json) and [current matrix](after.json), with CSV copies.
- [Paired baseline](paired-before.json) and [paired current](paired-after.json).
- [Nine-pair baseline](stability-before.json) and [nine-pair current](stability-after.json); an empty results array means no elapsed cell required this follow-up.
- [Environment](environment.json).

The new-workflow and dual-Lua API measurements remain in the main phase 3 report. This independent runner specifically rechecks original scan behavior against the retained baseline.
