# Clean-runner scan comparison

Baseline `4cf6246270ce5eccd7f640a8d5cd0abbf2b3ce4e`; current `97e3713e6ed465f40fa405944d288eb3c81cdfde`. Run `46466442398`, attempt `1`. Executable hashes and every sample are retained in the adjacent JSON/CSV files.

Host: AMD EPYC 9V74 80-Core Processor                , 4 logical processors; Windows-2025Server-10.0.26100-SP0. Usable physical memory 15.99 GiB, available before measurement 13.31 GiB. `rustc 1.100.1 (20ddd0171 2026-11-25)`.

Both release builds finish before measurement. Fixed seed, four workers, identical source sizes, fresh target/scanner processes, three repetitions per full-matrix cell, and no cache flush. Setup is excluded from scanner timing. Above-threshold elapsed cells and the 1 GiB floating-point CPU control run in alternating old/new pairs. Remaining elapsed flags receive nine further pairs. CPU is process CPU; matching time is summed worker wall time. This separates measurement from attribution and does not turn a timing flag into a code-regression conclusion.

Latest elapsed flags above 10%: **none**. Latest matching-phase flags above 10%: **none**.

## Latest evidence per cell

| Scenario | MiB | Evidence | Repeats/side | Before/after elapsed s | Change | Before/after CPU s | Before/after matching s |
| --- | ---: | --- | ---: | ---: | ---: | ---: | ---: |
| exact | 64 | full matrix | 3 / 3 | 0.0516 / 0.0316 | -38.7% | 0.2031 / 0.1250 | 0.1911 / 0.1099 |
| exact-f32 | 64 | full matrix | 3 / 3 | 0.0714 / 0.0502 | -29.7% | 0.2656 / 0.1875 | 0.2553 / 0.1741 |
| unknown | 64 | full matrix | 3 / 3 | 0.0448 / 0.0339 | -24.2% | 0.1719 / 0.1250 | 0.1341 / 0.0915 |
| changed | 64 | full matrix | 3 / 3 | 0.0733 / 0.0692 | -5.5% | 0.2812 / 0.2500 | 0.2463 / 0.2312 |
| dense | 64 | full matrix | 3 / 3 | 0.2484 / 0.1241 | -50.1% | 0.8750 / 0.4688 | 0.9106 / 0.4393 |
| exact | 256 | full matrix | 3 / 3 | 0.2136 / 0.1197 | -44.0% | 0.7812 / 0.4375 | 0.8098 / 0.4406 |
| exact-f32 | 256 | full matrix | 3 / 3 | 0.2685 / 0.1917 | -28.6% | 1.0625 / 0.7344 | 1.0151 / 0.7061 |
| unknown | 256 | full matrix | 3 / 3 | 0.1654 / 0.1278 | -22.7% | 0.6250 / 0.5000 | 0.5140 / 0.3629 |
| changed | 256 | full matrix | 3 / 3 | 0.2775 / 0.2595 | -6.5% | 1.0781 / 1.0469 | 0.9854 / 0.9133 |
| dense | 256 | full matrix | 3 / 3 | 0.9059 / 0.4886 | -46.1% | 3.4375 / 1.9375 | 3.4331 / 1.7517 |
| exact | 1024 | full matrix | 3 / 3 | 0.8114 / 0.4828 | -40.5% | 3.1406 / 1.8281 | 3.1142 / 1.8014 |
| exact-f32 | 1024 | paired | 3 / 3 | 1.0871 / 0.7510 | -30.9% | 4.2344 / 2.8750 | 4.1273 / 2.7919 |
| unknown | 1024 | full matrix | 3 / 3 | 0.6624 / 0.5183 | -21.8% | 2.5156 / 1.9375 | 2.1147 / 1.5151 |
| changed | 1024 | full matrix | 3 / 3 | 1.0784 / 1.0364 | -3.9% | 4.2344 / 4.1094 | 3.8991 / 3.7030 |
| dense | 1024 | full matrix | 3 / 3 | 3.5790 / 1.9694 | -45.0% | 13.8594 / 7.6719 | 13.6146 / 7.1807 |

## Full-matrix resource envelope

Maximum peaks across three repetitions. Selected bytes describe logical scan coverage; source overlap/retries are not counted in this legacy counter. Peak working set includes setup and is not the buffer-budget value.

| Scenario | MiB | Before/after peak process MiB | Before/after peak files MiB | Selected bytes |
| --- | ---: | ---: | ---: | ---: |
| exact | 64 | 10.2 / 10.5 | 0.0 / 0.0 | 67108864 |
| exact-f32 | 64 | 9.8 / 10.2 | 0.0 / 0.0 | 67108864 |
| unknown | 64 | 9.8 / 10.2 | 72.0 / 72.0 | 67108864 |
| changed | 64 | 14.6 / 14.9 | 72.2 / 72.2 | 67108864 |
| dense | 64 | 9.8 / 10.2 | 72.0 / 72.0 | 67108864 |
| exact | 256 | 9.8 / 10.3 | 0.0 / 0.0 | 268435456 |
| exact-f32 | 256 | 9.9 / 10.4 | 0.0 / 0.0 | 268435456 |
| unknown | 256 | 9.9 / 10.2 | 288.0 / 288.0 | 268435456 |
| changed | 256 | 14.7 / 15.1 | 288.8 / 288.8 | 268435456 |
| dense | 256 | 9.9 / 10.3 | 288.0 / 288.0 | 268435456 |
| exact | 1024 | 10.1 / 10.5 | 0.0 / 0.0 | 1073741824 |
| exact-f32 | 1024 | 10.3 / 10.7 | 0.2 / 0.2 | 1073741824 |
| unknown | 1024 | 10.1 / 10.5 | 1152.0 / 1152.0 | 1073741824 |
| changed | 1024 | 15.0 / 15.3 | 1155.0 / 1155.0 | 1073741824 |
| dense | 1024 | 10.1 / 10.5 | 1152.0 / 1152.0 | 1073741824 |

## Retained measurements

- [Baseline matrix](before.json) and [current matrix](after.json), with CSV copies.
- [Paired baseline](paired-before.json) and [paired current](paired-after.json).
- [Nine-pair baseline](stability-before.json) and [nine-pair current](stability-after.json); an empty results array means no elapsed cell required this follow-up.
- [Environment](environment.json).

The new-workflow and dual-Lua API measurements remain in the main phase 3 report. This independent runner specifically rechecks original scan behavior against the retained baseline.
