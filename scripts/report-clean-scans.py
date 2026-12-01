"""Report serial baseline/current scan measurements from a clean Windows runner."""
import argparse
import json
from pathlib import Path
import runpy


shared = runpy.run_path(str(Path(__file__).with_name("report-phase3.py")))
read, scan_rows = shared["read"], shared["scan_rows"]


def delta(old, new):
    return (new / old - 1) * 100


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--directory", type=Path, required=True)
    args = parser.parse_args()
    root = args.directory
    environment = read(root / "environment.json")
    before, after = read(root / "before.json"), read(root / "after.json")
    expected = {(scenario, size, repeat) for scenario in ("exact", "exact-f32", "unknown", "changed", "dense")
                for size in (64, 256, 1024) for repeat in (1, 2, 3)}
    for report in (before, after):
        rows = report["results"]
        assert len(rows) == len(expected)
        assert {(r["scenario"], r["size_mib"], r["repeat"]) for r in rows} == expected
        assert all(r["stats"]["complete"] and r["stats"]["unreadable_bytes"] == 0 for r in rows)
    baseline, current = scan_rows(before), scan_rows(after)
    latest = {key: (baseline[key], current[key], "full matrix") for key in baseline}
    sections = []
    for prefix in ("paired", "stability"):
        old, new = scan_rows(read(root / f"{prefix}-before.json")), scan_rows(read(root / f"{prefix}-after.json"))
        assert old.keys() == new.keys()
        for key in old:
            latest[key] = (old[key], new[key], prefix)
        sections.append((prefix, old, new))
    elapsed_flags = [f"{s}/{n}" for (s, n), (old, new, _) in latest.items() if new["elapsed"] > old["elapsed"] * 1.1]
    matching_flags = [f"{s}/{n}" for (s, n), (old, new, _) in latest.items() if new["match"] > old["match"] * 1.1]
    lines = ["# Clean-runner scan comparison", "",
             f"Baseline `{before['source_revision']}`; current `{after['source_revision']}`. Run `{environment.get('github_run_id')}`, attempt `{environment.get('github_run_attempt')}`. Executable hashes and every sample are retained in the adjacent JSON/CSV files.", "",
             f"Host: {environment['cpu_name']}, {environment['logical_processors']} logical processors; {environment['operating_system']}. Usable physical memory {environment['physical_memory_bytes']/2**30:.2f} GiB, available before measurement {environment['available_memory_bytes']/2**30:.2f} GiB. `{environment['rustc']}`.", "",
             "Both release builds finish before measurement. Fixed seed, four workers, identical source sizes, fresh target/scanner processes, three repetitions per full-matrix cell, and no cache flush. Setup is excluded from scanner timing. Above-threshold elapsed cells and the 1 GiB floating-point CPU control run in alternating old/new pairs. Remaining elapsed flags receive nine further pairs. CPU is process CPU; matching time is summed worker wall time. This separates measurement from attribution and does not turn a timing flag into a code-regression conclusion.", "",
             f"Latest elapsed flags above 10%: **{', '.join(elapsed_flags) or 'none'}**. Latest matching-phase flags above 10%: **{', '.join(matching_flags) or 'none'}**.", "",
             "## Latest evidence per cell", "",
             "| Scenario | MiB | Evidence | Repeats/side | Before/after elapsed s | Change | Before/after CPU s | Before/after matching s |",
             "| --- | ---: | --- | ---: | ---: | ---: | ---: | ---: |"]
    for (scenario, size), (old, new, source) in latest.items():
        lines.append(f"| {scenario} | {size} | {source} | {old['n']} / {new['n']} | {old['elapsed']:.4f} / {new['elapsed']:.4f} | {delta(old['elapsed'],new['elapsed']):+.1f}% | {old['cpu']:.4f} / {new['cpu']:.4f} | {old['match']:.4f} / {new['match']:.4f} |")
    lines += ["", "## Full-matrix resource envelope", "", "Maximum peaks across three repetitions. Selected bytes describe logical scan coverage; source overlap/retries are not counted in this legacy counter. Peak working set includes setup and is not the buffer-budget value.", "",
              "| Scenario | MiB | Before/after peak process MiB | Before/after peak files MiB | Selected bytes |",
              "| --- | ---: | ---: | ---: | ---: |"]
    for (scenario, size), old in baseline.items():
        new = current[(scenario, size)]
        lines.append(f"| {scenario} | {size} | {old['peak']/2**20:.1f} / {new['peak']/2**20:.1f} | {old['disk']/2**20:.1f} / {new['disk']/2**20:.1f} | {int(new['read'])} |")
    lines += ["", "## Retained measurements", "",
              "- [Baseline matrix](before.json) and [current matrix](after.json), with CSV copies.",
              "- [Paired baseline](paired-before.json) and [paired current](paired-after.json).",
              "- [Nine-pair baseline](stability-before.json) and [nine-pair current](stability-after.json); an empty results array means no elapsed cell required this follow-up.",
              "- [Environment](environment.json).", "",
              "The new-workflow and dual-Lua API measurements remain in the main phase 3 report. This independent runner specifically rechecks original scan behavior against the retained baseline."]
    (root / "report.md").write_text("\n".join(lines) + "\n", encoding="utf-8")
    summary = {"elapsed_above_ten_percent": elapsed_flags, "matching_above_ten_percent": matching_flags,
               "baseline_revision": before["source_revision"], "current_revision": after["source_revision"],
               "github_run_id": environment.get("github_run_id")}
    (root / "summary.json").write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(summary))


if __name__ == "__main__":
    main()
