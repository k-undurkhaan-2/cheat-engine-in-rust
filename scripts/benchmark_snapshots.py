"""Reproducible six-mode snapshot matrix and original scan regression controls."""
import argparse
import csv
import hashlib
import json
import os
from pathlib import Path
import platform
import subprocess
import time


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cer", type=Path, default=Path("target/release/cer.exe"))
    parser.add_argument("--sizes", default="64,256,1024")
    parser.add_argument("--repeats", type=int, default=3)
    parser.add_argument("--output", type=Path, default=Path("target/benchmarks/phase-2.json"))
    parser.add_argument("--skip-controls", action="store_true")
    args = parser.parse_args()
    scenarios = [f"snapshot-{mode}-{sampling}" for mode in ("exact-pool", "candidate-windows", "memory-regions") for sampling in ("fixed", "rediscover")]
    if not args.skip_controls:
        scenarios += ["exact", "unknown", "changed", "dense"]
    args.output.parent.mkdir(parents=True, exist_ok=True)
    with args.cer.open("rb") as file:
        executable_sha256 = hashlib.file_digest(file, "sha256").hexdigest()
    git = lambda *args: subprocess.check_output(["git", *args], text=True).strip()
    report = {"schema_version": 1, "source_revision": git("rev-parse", "HEAD"), "source_dirty": bool(git("status", "--porcelain")), "executable_sha256": executable_sha256, "seed": "5eedcafef00d1234", "profile": "release", "platform": platform.platform(), "processor": os.environ.get("PROCESSOR_IDENTIFIER"), "logical_cpus": os.cpu_count(), "started_unix": time.time(), "repeats": args.repeats, "notes": "Fresh scanner and fixed-seed target per sample. Sparse snapshot matches seeded every 64 KiB. Captures one frame; fixed includes seed discovery and reread. Export is JSONL to an actual file including flush. Peak logical capture disk sampled every 10 ms, excludes export; short-lived temporary peaks may be missed. Working-set high water includes capture, verify and export. Final and export disk bytes are exact logical sizes. Target allocation/preparation excluded from measured CPU and time.", "results": []}
    for size in map(int, args.sizes.split(',')):
        for scenario in scenarios:
            for repeat in range(1, args.repeats + 1):
                print(f"{size} MiB {scenario} {repeat}/{args.repeats}", flush=True)
                result = subprocess.run([str(args.cer), "--json", "bench-worker", "--size", str(size), "--scenario", scenario, "--workers", "4"], capture_output=True, text=True, check=True)
                row = json.loads(result.stdout)
                row["repeat"] = repeat
                report["results"].append(row)
                # Checkpoint after every successful sample so an interrupted matrix is reviewable.
                args.output.write_text(json.dumps(report, indent=2), encoding="utf-8")
    rows = []
    for row in report["results"]:
        flat = {key: value for key, value in row.items() if not isinstance(value, (dict, list))}
        stats = row.get("report", {}).get("last", row.get("stats", {}))
        flat.update({key: value for key, value in stats.items() if not isinstance(value, (dict, list))})
        rows.append(flat)
    with args.output.with_suffix(".csv").open("w", newline="", encoding="utf-8") as file:
        writer = csv.DictWriter(file, fieldnames=sorted(set().union(*(r.keys() for r in rows))))
        writer.writeheader()
        writer.writerows(rows)


if __name__ == "__main__":
    main()
