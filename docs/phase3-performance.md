# Phase 3 performance measurements

The initial implementation exposed extra work in the default candidate loop. Commit `d69de9a` moves optional address-suffix filtering out of that loop and restores direct handling of unknown/changed/unchanged predicates. This report retains the original screen, the correction, and every follow-up sample.

Latest elapsed-time comparisons above the 10% repeat threshold: **dense/64 MiB, exact-f32/1024 MiB**. Optimized candidate-matching cells above that threshold: **0 of 15**. These observations apply to the workloads and host below; they are not a universal throughput guarantee.

An independent [clean Windows runner comparison](benchmarks/phase3/ci/report.md) repeats the baseline/current full scan matrices and paired follow-ups after compilation finishes. Its adjacent raw files and environment metadata are retained separately from this implementation-host history. Use that report to assess the remaining local elapsed-time flags under a fresh runner's memory conditions.

The additional 1 GiB native-f32 CPU control prompted `9c25059`, which selects native exact matching once per block and directly reuses the existing typed comparator. Its paired follow-up measures CPU 0.6406 s to 0.3906 s (-39.0%), elapsed 2.3742 s to 2.8087 s (+18.3%), and summed matching time 2.6738 s to 1.8413 s. Both the triggering measurements and this follow-up are retained below.

## Method and limits

Host: 12th Gen Intel(R) Core(TM) i5-12500, 12 logical processors, 7.70 GiB usable physical RAM, Microsoft Windows 10.0.22631 X64; `rustc 1.100.1 (20ddd0171 2026-11-25)`. Source/temporary files use volume `D:`. See [environment metadata](benchmarks/phase3/environment.json); available RAM, clock/thermal state and caches were not fixed.

Release builds on the same Windows host, fixed xorshift seed `5eedcafef00d1234`, four scan workers, 64/256/1024 MiB and three repetitions per full-matrix cell. The baseline is `master@4cf6246`; raw JSON/CSV preserve executable hashes, host metadata and every sample. Target setup and rescan preparation are excluded from measured scan time. OS file caches are not flushed. CPU is scanner process CPU; peak working set includes setup and is not the temporary-buffer budget.

Some initial baseline samples overlapped compilation, so the original matrix is a screening result. Follow-up old/new measurements run serially on the same volume, alternate execution order within each pair, and do not overlap compilation or another test suite. Cells above the elapsed-time threshold were repeated; persistent variability in the small disk workloads prompted nine and then 31 repetitions. All earlier results remain visible. Host cache and scheduling variability limit attribution of isolated faster or slower samples to code.

Short CPU samples often differ by about 0.015625 s or report zero; percentage comparisons of those values are unstable. The CPU control below also rechecks the 1 GiB floating-point workload without concurrent compilation. New-workflow measurements count actual requested/transferred target bytes; saved-result file reads are not target-process reads.

## Latest comparison by workload

Each row uses the latest retained evidence for that cell. Full-screen rows compare separate matrices; paired rows compare adjacent baseline/current executions. CPU values and all previous measurements remain below.

| Scenario | MiB | Evidence | Repeats per side | Before s | After s | Change | Before/after CPU s |
| --- | ---: | --- | ---: | ---: | ---: | ---: | ---: |
| exact | 64 | native exact release screen | 3 / 3 | 0.0355 | 0.0183 | -48.3% | 0.031 / 0.016 |
| exact-f32 | 64 | native exact release screen | 3 / 3 | 0.0535 | 0.0384 | -28.3% | 0.094 / 0.062 |
| unknown | 64 | 31-repeat small I/O stability | 31 / 31 | 0.2868 | 0.2248 | -21.6% | 0.016 / 0.016 |
| changed | 64 | final paired | 3 / 3 | 0.2667 | 0.2102 | -21.2% | 0.031 / 0.031 |
| dense | 64 | native exact paired follow-up | 3 / 3 | 0.3646 | 0.4827 | +32.4% | 0.203 / 0.078 |
| exact | 256 | native exact release screen | 3 / 3 | 0.1183 | 0.0671 | -43.2% | 0.234 / 0.141 |
| exact-f32 | 256 | native exact release screen | 3 / 3 | 0.1853 | 0.1363 | -26.4% | 0.469 / 0.250 |
| unknown | 256 | final paired | 3 / 3 | 3.3987 | 2.7091 | -20.3% | 0.078 / 0.078 |
| changed | 256 | nine-repeat stability | 9 / 9 | 0.5331 | 0.3568 | -33.1% | 0.234 / 0.219 |
| dense | 256 | native exact paired follow-up | 3 / 3 | 3.2292 | 2.8177 | -12.7% | 0.406 / 0.172 |
| exact | 1024 | native exact paired follow-up | 3 / 3 | 0.4613 | 0.2509 | -45.6% | 1.188 / 0.719 |
| exact-f32 | 1024 | native exact paired follow-up | 3 / 3 | 2.3742 | 2.8087 | +18.3% | 0.641 / 0.391 |
| unknown | 1024 | full screen | 3 / 3 | 21.8397 | 12.8728 | -41.1% | 0.297 / 0.203 |
| changed | 1024 | full screen | 3 / 3 | 26.2445 | 24.2845 | -7.5% | 0.547 / 0.547 |
| dense | 1024 | native exact release screen | 3 / 3 | 16.8943 | 13.8419 | -18.1% | 1.250 / 0.828 |

## Initial implementation before tuning

| Scenario | MiB | Before median s | After median s | Change | Before/after CPU s | After peak MiB | Peak files MiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| exact | 64 | 0.0355 | 0.0363 | +2.4% | 0.031 / 0.047 | 9.8 | 0.0 |
| exact-f32 | 64 | 0.0535 | 0.0526 | -1.8% | 0.094 / 0.109 | 9.8 | 0.0 |
| unknown | 64 | 0.2533 | 0.6237 | +146.2% | 0.047 / 0.000 | 9.8 | 72.0 |
| changed | 64 | 0.0542 | 0.0687 | +26.8% | 0.078 / 0.078 | 14.5 | 72.2 |
| dense | 64 | 0.2412 | 0.5269 | +118.4% | 0.234 / 0.156 | 9.8 | 72.0 |
| exact | 256 | 0.1183 | 0.1147 | -3.1% | 0.234 / 0.234 | 9.8 | 0.0 |
| exact-f32 | 256 | 0.1853 | 0.1880 | +1.4% | 0.469 / 0.375 | 9.9 | 0.0 |
| unknown | 256 | 3.0051 | 2.5192 | -16.2% | 0.094 / 0.047 | 9.8 | 288.0 |
| changed | 256 | 0.5602 | 1.0004 | +78.6% | 0.266 / 0.281 | 14.6 | 288.8 |
| dense | 256 | 3.3257 | 3.7769 | +13.6% | 0.562 / 0.531 | 9.8 | 288.0 |
| exact | 1024 | 0.6157 | 0.4791 | -22.2% | 1.188 / 1.328 | 10.0 | 0.0 |
| exact-f32 | 1024 | 2.8315 | 0.9756 | -65.5% | 0.656 / 1.953 | 10.2 | 0.2 |
| unknown | 1024 | 21.8397 | 13.0114 | -40.4% | 0.297 / 0.297 | 10.0 | 1152.0 |
| changed | 1024 | 26.2445 | 20.8194 | -20.7% | 0.547 / 0.531 | 14.8 | 1155.0 |
| dense | 1024 | 16.8943 | 15.7442 | -6.8% | 1.250 / 1.438 | 10.0 | 1152.0 |

All samples must have complete coverage, zero unreadable bytes and the expected result count; the measurement script rejects a sample otherwise. Raw scan `scanned_bytes` counts selected source bytes. The phase 3 worker additionally counts actual read requests and transferred bytes, including retry/overlap reads.

Initial cells above the 10% repeat threshold: unknown/64 MiB, changed/64 MiB, dense/64 MiB, changed/256 MiB, dense/256 MiB.

## Initial paired retest comparison

Evidence: [retest-before.json](benchmarks/phase3/retest-before.json), [retest-after.json](benchmarks/phase3/retest-after.json).

| Scenario | MiB | Before s | After s | Change | Before/after CPU s |
| --- | ---: | ---: | ---: | ---: | ---: |
| changed | 64 | 0.2523 | 0.0606 | -76.0% | 0.031 / 0.078 |
| changed | 256 | 0.6148 | 0.3206 | -47.8% | 0.297 / 0.344 |
| dense | 64 | 0.2600 | 0.2519 | -3.1% | 0.219 / 0.250 |
| dense | 256 | 2.8764 | 2.7199 | -5.4% | 0.359 / 0.438 |
| exact | 1024 | 0.5063 | 0.4741 | -6.4% | 1.188 / 1.188 |
| unknown | 64 | 0.1152 | 0.1621 | +40.7% | 0.000 / 0.016 |

## Optimized release screen comparison

Evidence: [before.json](benchmarks/phase3/before.json), [optimized-after.json](benchmarks/phase3/optimized-after.json).

| Scenario | MiB | Before s | After s | Change | Before/after CPU s |
| --- | ---: | ---: | ---: | ---: | ---: |
| exact | 64 | 0.0355 | 0.0271 | -23.5% | 0.031 / 0.047 |
| exact-f32 | 64 | 0.0535 | 0.0509 | -5.0% | 0.094 / 0.109 |
| unknown | 64 | 0.2533 | 1.0437 | +312.1% | 0.047 / 0.016 |
| changed | 64 | 0.0542 | 0.1249 | +130.4% | 0.078 / 0.016 |
| dense | 64 | 0.2412 | 0.7490 | +210.5% | 0.234 / 0.125 |
| exact | 256 | 0.1183 | 0.0872 | -26.3% | 0.234 / 0.188 |
| exact-f32 | 256 | 0.1853 | 0.1807 | -2.5% | 0.469 / 0.438 |
| unknown | 256 | 3.0051 | 4.8309 | +60.8% | 0.094 / 0.047 |
| changed | 256 | 0.5602 | 0.6098 | +8.9% | 0.266 / 0.203 |
| dense | 256 | 3.3257 | 4.6735 | +40.5% | 0.562 / 0.219 |
| exact | 1024 | 0.6157 | 0.5236 | -15.0% | 1.188 / 1.141 |
| exact-f32 | 1024 | 2.8315 | 2.2385 | -20.9% | 0.656 / 0.500 |
| unknown | 1024 | 21.8397 | 12.8728 | -41.1% | 0.297 / 0.203 |
| changed | 1024 | 26.2445 | 24.2845 | -7.5% | 0.547 / 0.547 |
| dense | 1024 | 16.8943 | 20.7494 | +22.8% | 1.250 / 0.953 |

## Final paired comparison

Evidence: [final-before.json](benchmarks/phase3/final-before.json), [final-after.json](benchmarks/phase3/final-after.json).

| Scenario | MiB | Before s | After s | Change | Before/after CPU s |
| --- | ---: | ---: | ---: | ---: | ---: |
| changed | 64 | 0.2667 | 0.2102 | -21.2% | 0.031 / 0.031 |
| changed | 256 | 0.5983 | 0.7800 | +30.4% | 0.234 / 0.266 |
| dense | 64 | 0.1989 | 0.2416 | +21.4% | 0.266 / 0.219 |
| dense | 256 | 2.6403 | 2.7685 | +4.9% | 0.391 / 0.312 |
| dense | 1024 | 15.7314 | 18.4706 | +17.4% | 1.359 / 0.969 |
| exact | 1024 | 0.4308 | 0.3915 | -9.1% | 1.156 / 1.094 |
| exact-f32 | 64 | 0.0501 | 0.0487 | -2.9% | 0.109 / 0.078 |
| unknown | 64 | 0.0391 | 0.1331 | +240.6% | 0.047 / 0.047 |
| unknown | 256 | 3.3987 | 2.7091 | -20.3% | 0.078 / 0.078 |

## Nine-repeat stability comparison

Evidence: [stability-before.json](benchmarks/phase3/stability-before.json), [stability-after.json](benchmarks/phase3/stability-after.json).

| Scenario | MiB | Before s | After s | Change | Before/after CPU s |
| --- | ---: | ---: | ---: | ---: | ---: |
| changed | 256 | 0.5331 | 0.3568 | -33.1% | 0.234 / 0.219 |
| dense | 64 | 0.2068 | 0.2499 | +20.9% | 0.297 / 0.219 |
| dense | 1024 | 13.5721 | 13.7990 | +1.7% | 1.156 / 1.062 |
| unknown | 64 | 0.2440 | 0.5421 | +122.1% | 0.016 / 0.016 |

## 31-repeat small i/o stability comparison

Evidence: [io-stability-before.json](benchmarks/phase3/io-stability-before.json), [io-stability-after.json](benchmarks/phase3/io-stability-after.json).

| Scenario | MiB | Before s | After s | Change | Before/after CPU s |
| --- | ---: | ---: | ---: | ---: | ---: |
| dense | 64 | 0.4720 | 0.4758 | +0.8% | 0.156 / 0.141 |
| unknown | 64 | 0.2868 | 0.2248 | -21.6% | 0.016 / 0.016 |

## Floating-point cpu control comparison

Evidence: [cpu-control-before.json](benchmarks/phase3/cpu-control-before.json), [cpu-control-after.json](benchmarks/phase3/cpu-control-after.json).

| Scenario | MiB | Before s | After s | Change | Before/after CPU s |
| --- | ---: | ---: | ---: | ---: | ---: |
| exact-f32 | 1024 | 1.9873 | 1.3990 | -29.6% | 0.672 / 1.219 |

## Native exact release screen comparison

Evidence: [before.json](benchmarks/phase3/before.json), [native-screen-after.json](benchmarks/phase3/native-screen-after.json).

| Scenario | MiB | Before s | After s | Change | Before/after CPU s |
| --- | ---: | ---: | ---: | ---: | ---: |
| exact | 64 | 0.0355 | 0.0183 | -48.3% | 0.031 / 0.016 |
| exact-f32 | 64 | 0.0535 | 0.0384 | -28.3% | 0.094 / 0.062 |
| dense | 64 | 0.2412 | 1.5626 | +547.8% | 0.234 / 0.031 |
| exact | 256 | 0.1183 | 0.0671 | -43.2% | 0.234 / 0.141 |
| exact-f32 | 256 | 0.1853 | 0.1363 | -26.4% | 0.469 / 0.250 |
| dense | 256 | 3.3257 | 5.3590 | +61.1% | 0.562 / 0.219 |
| exact | 1024 | 0.6157 | 0.7967 | +29.4% | 1.188 / 0.672 |
| exact-f32 | 1024 | 2.8315 | 2.2510 | -20.5% | 0.656 / 0.469 |
| dense | 1024 | 16.8943 | 13.8419 | -18.1% | 1.250 / 0.828 |

## Native exact paired follow-up comparison

Evidence: [exact-tuned-before.json](benchmarks/phase3/exact-tuned-before.json), [exact-tuned-after.json](benchmarks/phase3/exact-tuned-after.json).

| Scenario | MiB | Before s | After s | Change | Before/after CPU s |
| --- | ---: | ---: | ---: | ---: | ---: |
| dense | 64 | 0.3646 | 0.4827 | +32.4% | 0.203 / 0.078 |
| dense | 256 | 3.2292 | 2.8177 | -12.7% | 0.406 / 0.172 |
| exact | 1024 | 0.4613 | 0.2509 | -45.6% | 1.188 / 0.719 |
| exact-f32 | 1024 | 2.3742 | 2.8087 | +18.3% | 0.641 / 0.391 |

## Candidate matching phase

These are summed worker wall times, not process CPU. They separate candidate evaluation from source reads and snapshot I/O. The initial implementation and the optimized release are both retained.

| Scenario | MiB | Baseline s | Initial s | Optimized s | Change from baseline |
| --- | ---: | ---: | ---: | ---: | ---: |
| exact | 64 | 0.0993 | 0.1146 | 0.0828 | -16.6% |
| exact-f32 | 64 | 0.1561 | 0.1828 | 0.1549 | -0.7% |
| unknown | 64 | 0.0772 | 0.0872 | 0.0458 | -40.7% |
| changed | 64 | 0.1004 | 0.1393 | 0.0997 | -0.7% |
| dense | 64 | 0.4621 | 0.4943 | 0.3802 | -17.7% |
| exact | 256 | 0.4146 | 0.4074 | 0.2973 | -28.3% |
| exact-f32 | 256 | 0.6162 | 0.6771 | 0.5731 | -7.0% |
| unknown | 256 | 0.2997 | 0.3544 | 0.1737 | -42.0% |
| changed | 256 | 0.4312 | 0.4902 | 0.3270 | -24.2% |
| dense | 256 | 1.7871 | 1.9662 | 1.4455 | -19.1% |
| exact | 1024 | 1.6360 | 1.7446 | 1.3900 | -15.0% |
| exact-f32 | 1024 | 2.5376 | 2.7960 | 2.3726 | -6.5% |
| unknown | 1024 | 1.1346 | 1.3995 | 0.7243 | -36.2% |
| changed | 1024 | 1.6299 | 1.9774 | 1.5152 | -7.0% |
| dense | 1024 | 6.9183 | 7.8987 | 6.2051 | -10.3% |

## Original scan resource envelope

Maximum peaks from each three-repeat full screen; selected bytes are per sample. Raw reports retain the resources for all paired follow-ups as well.

| Scenario | MiB | Before/optimized peak process MiB | Before/optimized peak files MiB | Selected bytes |
| --- | ---: | ---: | ---: | ---: |
| exact | 64 | 9.7 / 9.7 | 0.0 / 0.0 | 67108864 |
| exact-f32 | 64 | 9.4 / 9.7 | 0.0 / 0.0 | 67108864 |
| unknown | 64 | 9.4 / 9.7 | 72.0 / 72.0 | 67108864 |
| changed | 64 | 14.1 / 14.4 | 72.2 / 72.2 | 67108864 |
| dense | 64 | 9.4 / 9.7 | 72.0 / 72.0 | 67108864 |
| exact | 256 | 9.4 / 9.7 | 0.0 / 0.0 | 268435456 |
| exact-f32 | 256 | 9.5 / 9.8 | 0.0 / 0.0 | 268435456 |
| unknown | 256 | 9.4 / 9.7 | 288.0 / 288.0 | 268435456 |
| changed | 256 | 14.2 / 14.6 | 288.8 / 288.8 | 268435456 |
| dense | 256 | 9.4 / 9.8 | 288.0 / 288.0 | 268435456 |
| exact | 1024 | 9.7 / 10.0 | 0.0 / 0.0 | 1073741824 |
| exact-f32 | 1024 | 9.8 / 10.1 | 0.2 / 0.2 | 1073741824 |
| unknown | 1024 | 9.7 / 10.0 | 1152.0 / 1152.0 | 1073741824 |
| changed | 1024 | 14.5 / 14.8 | 1155.0 / 1155.0 | 1073741824 |
| dense | 1024 | 9.7 / 10.0 | 1152.0 / 1152.0 | 1073741824 |

## Lua 5.3 / new workflows

Evidence: [features-lua53.json](benchmarks/phase3/features-lua53.json), revision `d69de9a`. Times are medians and peaks are maxima across three repetitions. The later native-exact loop specialization is measured separately; the new-workflow matrix retains its original executable hashes and is not relabeled as a later build.

| Operation | MiB source | Median s | Median CPU s | Peak process MiB | Requested/transferred target bytes | Sampled peak files MiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| greater-than | 64 | 0.0311 | 0.016 | 9.9 | 67109053 / 67109053 | 0.0 |
| sparse-pages | 64 | 0.3590 | 0.141 | 9.9 | 0 / 0 | 0.0 |
| dense-pages | 64 | 0.1627 | 0.078 | 10.1 | 0 / 0 | 72.0 |
| increased-by | 64 | 0.0195 | 0.016 | 14.7 | 67109053 / 67109053 | 0.0 |
| rounded | 64 | 0.2451 | 0.547 | 14.7 | 67109053 / 67109053 | 0.0 |
| pointer-map | 64 | 0.2600 | 0.016 | 14.7 | 67108864 / 67108864 | 0.8 |
| pointer-scan | 64 | 0.1835 | 0.000 | 14.7 | 0 / 0 | 1.0 |
| pointer-rescan | 64 | 0.2160 | 0.016 | 14.7 | 0 / 0 | 1.2 |
| ct-batch-read | 64 | 0.0158 | 0.000 | 50.7 | 40000 / 40000 | 0.9 |
| ct-batch-write | 64 | 1.7740 | 0.688 | 50.9 | 0 / 0 | 0.9 |
| lua-api | 64 | 0.0833 | 0.031 | 50.9 | 400000 / 400000 | 0.9 |
| greater-than | 256 | 0.0947 | 0.234 | 10.0 | 268436221 / 268436221 | 0.0 |
| sparse-pages | 256 | 0.3270 | 0.078 | 10.0 | 0 / 0 | 0.0 |
| dense-pages | 256 | 0.2014 | 0.094 | 10.2 | 0 / 0 | 288.0 |
| increased-by | 256 | 0.0439 | 0.047 | 14.8 | 268436221 / 268436221 | 0.1 |
| rounded | 256 | 0.9040 | 2.469 | 14.8 | 268436221 / 268436221 | 0.0 |
| pointer-map | 256 | 0.5147 | 0.188 | 14.8 | 268435456 / 268435456 | 2.0 |
| pointer-scan | 256 | 0.2164 | 0.031 | 14.8 | 0 / 0 | 4.1 |
| pointer-rescan | 256 | 0.2679 | 0.031 | 14.8 | 0 / 0 | 4.8 |
| ct-batch-read | 256 | 0.0164 | 0.000 | 50.4 | 40000 / 40000 | 3.5 |
| ct-batch-write | 256 | 9.7594 | 5.547 | 51.0 | 0 / 0 | 3.5 |
| lua-api | 256 | 0.0783 | 0.031 | 51.0 | 400000 / 400000 | 3.5 |
| greater-than | 1024 | 1.6680 | 0.375 | 10.2 | 1073744893 / 1073744893 | 0.2 |
| sparse-pages | 1024 | 0.4298 | 0.078 | 10.2 | 0 / 0 | 0.2 |
| dense-pages | 1024 | 3.5360 | 0.062 | 10.3 | 0 / 0 | 1152.0 |
| increased-by | 1024 | 2.3297 | 0.234 | 15.1 | 1073744893 / 1073744893 | 0.3 |
| rounded | 1024 | 4.9791 | 3.703 | 15.1 | 1073744893 / 1073744893 | 0.2 |
| pointer-map | 1024 | 5.3702 | 0.547 | 15.1 | 1073741824 / 1073741824 | 12.0 |
| pointer-scan | 1024 | 0.5011 | 0.047 | 15.1 | 0 / 0 | 18.9 |
| pointer-rescan | 1024 | 0.6564 | 0.094 | 15.1 | 0 / 0 | 21.8 |
| ct-batch-read | 1024 | 0.0253 | 0.000 | 50.9 | 40000 / 40000 | 14.1 |
| ct-batch-write | 1024 | 78.1467 | 30.547 | 51.6 | 0 / 0 | 14.1 |
| lua-api | 1024 | 0.0804 | 0.000 | 51.6 | 400000 / 400000 | 14.1 |

## Lua 5.4 / new workflows

Evidence: [features-lua54.json](benchmarks/phase3/features-lua54.json), revision `d69de9a`. Times are medians and peaks are maxima across three repetitions. The later native-exact loop specialization is measured separately; the new-workflow matrix retains its original executable hashes and is not relabeled as a later build.

| Operation | MiB source | Median s | Median CPU s | Peak process MiB | Requested/transferred target bytes | Sampled peak files MiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| greater-than | 64 | 0.0286 | 0.047 | 9.8 | 67109053 / 67109053 | 0.0 |
| sparse-pages | 64 | 0.3223 | 0.094 | 9.8 | 0 / 0 | 0.0 |
| dense-pages | 64 | 0.1522 | 0.016 | 10.0 | 0 / 0 | 72.0 |
| increased-by | 64 | 0.0172 | 0.000 | 14.6 | 67109053 / 67109053 | 0.0 |
| rounded | 64 | 0.2242 | 0.578 | 14.6 | 67109053 / 67109053 | 0.0 |
| pointer-map | 64 | 0.2259 | 0.031 | 14.6 | 67108864 / 67108864 | 0.5 |
| pointer-scan | 64 | 0.1750 | 0.016 | 14.6 | 0 / 0 | 1.0 |
| pointer-rescan | 64 | 0.1968 | 0.016 | 14.6 | 0 / 0 | 1.2 |
| ct-batch-read | 64 | 0.0156 | 0.000 | 50.6 | 40000 / 40000 | 0.9 |
| ct-batch-write | 64 | 1.6300 | 0.594 | 50.8 | 0 / 0 | 0.9 |
| lua-api | 64 | 0.0765 | 0.031 | 50.8 | 400000 / 400000 | 0.9 |
| greater-than | 256 | 0.1018 | 0.203 | 10.0 | 268436221 / 268436221 | 0.0 |
| sparse-pages | 256 | 0.3235 | 0.094 | 10.0 | 0 / 0 | 0.0 |
| dense-pages | 256 | 0.1613 | 0.047 | 10.2 | 0 / 0 | 288.0 |
| increased-by | 256 | 0.0444 | 0.016 | 14.8 | 268436221 / 268436221 | 0.1 |
| rounded | 256 | 0.9068 | 2.188 | 14.8 | 268436221 / 268436221 | 0.0 |
| pointer-map | 256 | 0.4921 | 0.125 | 14.8 | 268435456 / 268435456 | 3.0 |
| pointer-scan | 256 | 0.2268 | 0.000 | 14.8 | 0 / 0 | 4.1 |
| pointer-rescan | 256 | 0.3180 | 0.031 | 14.8 | 0 / 0 | 5.0 |
| ct-batch-read | 256 | 0.0183 | 0.000 | 50.6 | 40000 / 40000 | 3.5 |
| ct-batch-write | 256 | 8.4604 | 3.531 | 50.9 | 0 / 0 | 3.5 |
| lua-api | 256 | 0.0743 | 0.047 | 50.9 | 400000 / 400000 | 3.5 |
| greater-than | 1024 | 3.3977 | 0.344 | 7.3 | 1073744893 / 1073744893 | 0.2 |
| sparse-pages | 1024 | 0.3710 | 0.125 | 7.3 | 0 / 0 | 0.2 |
| dense-pages | 1024 | 5.7356 | 0.047 | 7.6 | 0 / 0 | 1152.0 |
| increased-by | 1024 | 2.0555 | 0.297 | 12.3 | 1073744893 / 1073744893 | 0.4 |
| rounded | 1024 | 4.9305 | 3.156 | 12.3 | 1073744893 / 1073744893 | 0.2 |
| pointer-map | 1024 | 8.8662 | 0.406 | 12.3 | 1073741824 / 1073741824 | 12.0 |
| pointer-scan | 1024 | 1.2321 | 0.078 | 12.3 | 0 / 0 | 19.2 |
| pointer-rescan | 1024 | 0.8096 | 0.125 | 12.3 | 0 / 0 | 21.7 |
| ct-batch-read | 1024 | 0.0437 | 0.016 | 48.0 | 40000 / 40000 | 14.1 |
| ct-batch-write | 1024 | 57.2922 | 23.531 | 48.0 | 0 / 0 | 14.1 |
| lua-api | 1024 | 0.0796 | 0.031 | 48.0 | 400000 / 400000 | 14.1 |

The CT batch write stage grows with the target allocation size in this harness even though each batch still writes 10000 four-byte values. Table parsing is outside that stage, the derived record index is reused, and CT batch reads remain much shorter. The measurement includes real `WriteProcessMemory` calls and does not separate their Windows-internal costs; this source-size effect must not be attributed to the selected Lua interpreter. The raw values are retained rather than normalized away.

## Lua API cost

Microseconds per call, dividing each median 100000-call sample. This includes the Lua loop, binding and actual four-byte target read, not interpreter-only overhead.

| Lua | MiB source | Elapsed microseconds/call | CPU microseconds/call |
| --- | ---: | ---: | ---: |
| 5.3 | 64 | 0.833 | 0.312 |
| 5.3 | 256 | 0.783 | 0.312 |
| 5.3 | 1024 | 0.804 | 0.000 |
| 5.4 | 64 | 0.765 | 0.312 |
| 5.4 | 256 | 0.743 | 0.469 |
| 5.4 | 1024 | 0.796 | 0.312 |

## Separate combinatorial pointer case

The [combinations.json](benchmarks/phase3/combinations.json) workload connects eight pointer slots with depth eight. The independent expected count is `sum(P(8,k), k=1..8) = 109600`; the second run explicitly caps results at 1000 and must report truncation. Both directories are verified. These single-run startup-inclusive CPU/wall measurements are kept separate from the three-repeat normal workload.

| Search | Paths | Truncated | Elapsed s | CPU s | Peak process MiB | Logical result MiB |
| --- | ---: | --- | ---: | ---: | ---: | ---: |
| Full | 109600 | false | 2.3583 | 0.484 | 29.4 | 22.52 |
| Explicit cap | 1000 | true | 0.2613 | 0.000 | 6.3 | 0.20 |

## Interpretation and reproduction

The normal pointer workload reads every source byte but samples pointer slots at 4096-byte alignment, with one known result per 64 KiB and depth one. It measures index construction and validation with a controlled result count, not default pointer-width-aligned dense capture or arbitrary deep process graphs. Pointer extraction/search currently use a single streaming worker within the maximum-four-worker configuration; sorting and caches use the 256 MiB budget and 1 MiB input blocks. Scan pagination uses 1000 pages of up to 128 records (sequential and dispersed offsets), CT batches use 10000 records, and each Lua API sample performs 100000 reads. Peak working set is a lifetime high-water mark, so later stages inherit earlier peaks. File peaks are sampled every 20 ms and may miss shorter peaks; pointer metadata separately reports a conservative staging upper bound. Files from earlier stages remain included until their owning object is dropped. Setup between stages is excluded, so stage times do not sum to total harness wall time.

Retain the baseline release before changing its source; build both final backends with `scripts/package.ps1`. Run measurements serially without other build/test jobs. The commands below write fresh evidence under `target/benchmarks`, preserving the checked-in samples.

```powershell
.\scripts\measure-scans.ps1 -Executable <baseline-cer.exe> -Scenarios exact,exact-f32,unknown,changed,dense -Output target/benchmarks/before.json
.\scripts\measure-scans.ps1 -Executable target/dist/cer/cer.exe -Scenarios exact,exact-f32,unknown,changed,dense -Output target/benchmarks/after.json
.\scripts\measure-scan-comparison.ps1 -BeforeExecutable <baseline-cer.exe> -BeforeReport target/benchmarks/before.json -AfterReport target/benchmarks/after.json -OutputPrefix target/benchmarks/paired
.\scripts\measure-scan-comparison.ps1 -BeforeExecutable <baseline-cer.exe> -AdditionalCells unknown:64,dense:64 -OnlyAdditionalCells -Repeats 31 -OutputPrefix target/benchmarks/io-stability
.\scripts\measure-phase3.ps1 -LuaVersion 5.3 -Output target/benchmarks/features-lua53.json
.\scripts\measure-phase3.ps1 -LuaVersion 5.4 -Output target/benchmarks/features-lua54.json
python scripts/measure-pointer-combinations.py --output target/benchmarks/combinations.json
python scripts/report-phase3.py  # regenerate from checked-in evidence
```

Raw evidence: [benchmark files](benchmarks/phase3/). The scripts check command success, original-scan completeness/readability and known result counts. Functional correctness and interrupted publication have separate tests; performance samples do not replace those tests.
