# Independent Windows CI evidence

Two fresh Windows runners independently compared the retained `master@4cf6246`
release against phase 3. Both runs completed the Lua 5.3 and 5.4 verification
matrix, Python snapshot parity, release builds, distribution tests, and the
serial scan benchmark. Neither run retained an elapsed-time or candidate-matching
regression above 10% in the 15 scan cells after the prescribed follow-ups.

| Run | PR head | Tested merge revision | Evidence |
| --- | --- | --- | --- |
| [Initial validation](https://github.com/k-undurkhaan-2/cheat-engine-in-rust/actions/runs/46464492117) | `657436d` | `dd417f0620fd7d4ed94a0e9d0b21a9f6efc0a9d9` | [Report and raw files](initial/report.md) |
| [Final code validation](https://github.com/k-undurkhaan-2/cheat-engine-in-rust/actions/runs/46466442398) | `cedb716` | `97e3713e6ed465f40fa405944d288eb3c81cdfde` | [Report and raw files](report.md) |

The second run includes the companion-dispatch argument-terminator fix and its
package regression test. The scan implementation is unchanged between these two
runs. Final documentation/evidence commits do not change the measured code.

Each backend passed 74 Rust tests, including real x86/x64 target processes, target
restarts, the C++ ABI versions and execution modes, snapshots, pointers, CT
operations, and Lua lifecycle behavior. Rust/Python parity checked 12 combinations
and 24 frames. Distribution verification includes runtime selection, paths with
spaces, `--` argument boundaries, interactive and command-file input, cwd/stdio,
exit status, Ctrl+C, and missing or mismatched companions.

The implementation-host measurements remain in the [main performance report](../../../phase3-performance.md),
including its two elapsed-time flags, CPU optimization history, and all earlier
samples. Those flags did not reproduce on either independent runner. The hosts,
available memory, executable hashes, timing samples, and resource counters are
recorded separately; results from different machines are not pooled.

New pointer/CT/Lua workload measurements remain in the main report. The normal
pointer benchmark uses a controlled sparse slot alignment and known result count;
the separate 109600-path case measures combinatorial growth. These measurements
do not claim default dense pointer-map throughput on arbitrary process graphs.
