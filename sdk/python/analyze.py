"""Offline address-set/value-change analysis and candidate field-offset features."""
import argparse
import collections
import json
import math
import sqlite3
import struct
import tempfile
from pathlib import Path

from cer_snapshot import Dataset


def changes(dataset, first, last):
    """External-memory join: SQLite keeps large address sets off the Python heap."""
    with tempfile.TemporaryDirectory(prefix="cer-analysis-") as temp:
        with sqlite3.connect(Path(temp) / "sets.db") as db:
            db.execute("PRAGMA cache_size=-8192")
            db.execute("CREATE TABLE a (key TEXT PRIMARY KEY, address TEXT, bytes TEXT, valid TEXT, matched INTEGER)")
            db.execute("CREATE TABLE b (key TEXT PRIMARY KEY, address TEXT, bytes TEXT, valid TEXT, matched INTEGER)")
            for table, frame in (("a", first), ("b", last)):
                db.executemany(f"INSERT INTO {table} VALUES (?,?,?,?,?)", ((s["key"], s["address"], s["bytes"], s["valid"], s["matches"]) for s in dataset.iter_samples(frame)))
            count = lambda sql: db.execute(sql).fetchone()[0]
            new = count("SELECT count(*) FROM b LEFT JOIN a USING(key) WHERE a.key IS NULL")
            missing = count("SELECT count(*) FROM a LEFT JOIN b USING(key) WHERE b.key IS NULL")
            return {
                "added" if dataset.frame(first)["stats"]["discovery_complete"] else "newly_observed": new,
                "removed" if dataset.frame(last)["stats"]["discovery_complete"] else "unconfirmed": missing,
                "common": count("SELECT count(*) FROM a JOIN b USING(key)"),
                "value_changes": count("SELECT count(*) FROM a JOIN b USING(key) WHERE a.bytes != b.bytes AND a.valid NOT LIKE '%00%' AND b.valid NOT LIKE '%00%'"),
                "validity_changes": count("SELECT count(*) FROM a JOIN b USING(key) WHERE a.valid != b.valid"),
                "match_changes": count("SELECT count(*) FROM a JOIN b USING(key) WHERE a.matched IS NOT b.matched"),
                "address_moves": count("SELECT count(*) FROM a JOIN b USING(key) WHERE a.address != b.address"),
            }


def features(dataset, frame, before, after, limit):
    """Interpret each valid four-byte field at an offset as u32 and IEEE f32."""
    if dataset.frame(frame)["mode"] != "candidate-windows":
        raise ValueError("field features require candidate-windows")
    counters = collections.defaultdict(lambda: collections.Counter(samples=0, zero_u32=0, finite_f32=0))
    for ordinal, sample in enumerate(dataset.iter_samples(frame)):
        if ordinal >= limit:
            break
        address = int(sample["address"], 16)
        low = int(sample["window_start"], 16)
        high = low + sample["window_length"]
        first = max(low, address - before)
        end = min(high, address + after + 4)
        if first >= end:
            continue
        payload, flags = dataset.read_window(frame, first, end - first)
        for offset in range(-before, after + 1):
            if address + offset < low or address + offset + 4 > high:
                continue
            index = address + offset - first
            data, valid = payload[index:index + 4], flags[index:index + 4]
            if all(valid):
                row = counters[offset]
                row["samples"] += 1
                row["zero_u32"] += struct.unpack("<I", data)[0] == 0
                row["finite_f32"] += math.isfinite(struct.unpack("<f", data)[0])
    return [{"offset": offset, **counts} for offset, counts in sorted(counters.items())]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=("changes", "features"))
    parser.add_argument("directory")
    parser.add_argument("--first", type=int, default=0)
    parser.add_argument("--last", type=int, default=1)
    parser.add_argument("--before", type=int, default=16)
    parser.add_argument("--after", type=int, default=16)
    parser.add_argument("--limit", type=int, default=1000)
    args = parser.parse_args()
    dataset = Dataset(args.directory)
    dataset.verify()
    result = changes(dataset, args.first, args.last) if args.command == "changes" else features(dataset, args.first, args.before, args.after, args.limit)
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
