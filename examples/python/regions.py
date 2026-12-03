"""Inspect full region observations without attaching to a process."""
import argparse
import json
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "sdk" / "python"))
from cer_snapshot import Dataset

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("directory")
parser.add_argument("--frame", type=int, default=0)
args = parser.parse_args()
dataset = Dataset(args.directory)
dataset.verify()
for ordinal, sample in enumerate(dataset.iter_samples(args.frame)):
    if ordinal >= 100:
        break
    print(json.dumps({"key": sample["key"], **dataset.window_regions(
        args.frame, int(sample["window_start"], 16), sample["window_length"])}))
