"""Offline V3 region fixtures and corruption tests; no process attachment or DLL execution."""
import copy
import hashlib
import json
import os
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "sdk" / "python"))
from cer_snapshot import Dataset

NONE = (1 << 64) - 1


def region(base, state, protect, validity):
    return {"base": f"0x{base:016X}", "size": 4096, "readable": state == 0x1000,
            "writable": state == 0x1000, "executable": False,
            "copy_on_write": False if state == 0x1000 else None, "kind": "Private",
            "win32": {"state": state, "protect": protect, "type": 0x20000,
                      "allocation_base": "0x0000000000001000", "allocation_protect": 4, "valid_fields": validity}}


class Regions(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix="cer-regions-")
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.directory = self.root / "frame-0"
        self.directory.mkdir()
        block = {"base": "0x0000000000001FFC", "length": 8, "data_offset": 0, "valid_offset": 0, "started_us": 4, "finished_us": 5}
        payloads = {"selection.bin": struct.pack("<6Q", 0x1FFC, 4, 4, NONE, 0x1FFC, 8),
                    "sources.jsonl": b"", "blocks.jsonl": json.dumps(block).encode() + b"\n",
                    "data.bin": bytes(range(1, 9)), "valid.bin": b"\xff"}
        files = []
        for name, data in payloads.items():
            (self.directory / name).write_bytes(data)
            files.append({"name": name, "bytes": len(data), "sha256": hashlib.sha256(data).hexdigest()})
        stats = dict(records=1, valid_records=1, matching_records=0, requested_bytes=8, readable_bytes=8,
                     read_attempt_bytes=8, read_transferred_bytes=8, discovery_complete=True, capture_complete=True,
                     region_metadata_complete=True, discovery_seconds=0, sample_seconds=0, publish_seconds=0,
                     file_bytes=sum(e["bytes"] for e in files))
        self.meta = dict(version=3, index=0, mode="candidate-windows", sampling="fixed", scheduled_us=1,
                         started_us=1, finished_us=10, overrun_us=0, interval_ms=0, workers=1,
                         memory_budget=32 * 1024 * 1024, chunk_size=1024, stats=stats, scan=None,
                         source_sha256=None, modules=[], skipped=[], files=files,
                         regions=[region(0x1000, 0x1000, 4, 31), region(0x2000, 0x2000, 0xDEAD, 29)],
                         region_query={"started_us": 2, "finished_us": 3, "errors": []})
        self.manifest = dict(version=3, tool_version="test", identity={"pid": 1, "creation_time": 1, "pointer_width": 8},
                             request={"output": str(self.root), "mode": "candidate-windows", "sampling": "fixed",
                                      "source": {"kind": "addresses", "path": "unused.jsonl"}, "before": 0, "after": 4},
                             frames=[{"directory": "frame-0", "sha256": ""}])

    def publish(self):
        payload = json.dumps(self.meta).encode()
        (self.directory / "frame.json").write_bytes(payload)
        self.manifest["frames"][0]["sha256"] = hashlib.sha256(payload).hexdigest()
        (self.root / "manifest.json").write_text(json.dumps(self.manifest), encoding="utf-8")
        return Dataset(self.root)

    def rust(self, valid):
        if executable := os.environ.get("CER_TEST_READER"):
            result = subprocess.run([executable, "--json", "snapshot", "verify", str(self.root)], capture_output=True, text=True)
            self.assertEqual(result.returncode == 0, valid, result.stdout + result.stderr)

    def test_full_boundaries_and_reserved_raw_value(self):
        dataset = self.publish()
        dataset.verify()
        result = dataset.window_regions(0, 0x1FFC, 8)
        self.assertTrue(result["region_metadata_complete"])
        self.assertEqual([r["base"] for r in result["regions"]], ["0x0000000000001000", "0x0000000000002000"])
        self.assertEqual(result["regions"][1]["win32"]["protect"], 0xDEAD)
        self.assertEqual(len(dataset.window_regions(0, 0x1000, 4096)["regions"]), 1)
        self.assertEqual(next(dataset.iter_samples(0))["regions"], result["regions"])
        self.rust(True)

    def test_partial_metadata_and_byte_completeness_are_independent(self):
        self.meta["regions"].pop()
        self.meta["stats"]["region_metadata_complete"] = False
        self.meta["region_query"]["errors"] = [{"query_address": "0x0000000000002000", "start": "0x0000000000002000",
                                                "end": "0x0000000000002004", "win32_code": 5, "reason": "query failed"}]
        dataset = self.publish()
        dataset.verify()
        result = dataset.window_regions(0, 0x1FFF, 3)
        self.assertFalse(result["region_metadata_complete"])
        self.assertEqual(result["region_query_errors"][0]["end"], "0x0000000000002002")
        self.assertTrue(dataset.frame(0)["stats"]["capture_complete"])
        self.rust(True)

    def test_legacy_metadata_is_unknown(self):
        for version in (1, 2):
            self.manifest["version"] = self.meta["version"] = version
            dataset = self.publish()
            dataset.verify()
            self.assertIsNone(dataset.window_regions(0, 0x1FFC, 8)["region_metadata_complete"])
            self.assertNotIn("regions", next(dataset.iter_samples(0)))
            self.rust(True)

    def test_unresolved_and_empty_wow64_windows(self):
        self.manifest["identity"]["pointer_width"] = 4
        dataset = self.publish()
        dataset.verify()
        result = dataset.window_regions(0, NONE, 0)
        self.assertFalse(result["region_metadata_complete"])
        self.assertEqual(result["regions"], [])
        self.assertEqual(result["region_query_errors"], [])
        self.assertTrue(dataset.window_regions(0, 1 << 32, 0)["region_metadata_complete"])
        for address, length in ((NONE, 1), (1 << 32, 1), (-1, 0), (0, -1), (NONE + 1, 0)):
            with self.subTest(address=address, length=length), self.assertRaises(ValueError):
                dataset.window_regions(0, address, length)
        self.rust(True)

    def test_structural_corruption_is_rejected_after_rehash(self):
        original = copy.deepcopy(self.meta)
        mutations = [lambda m: m["regions"][0]["win32"].update(valid_fields=1),
                     lambda m: m["regions"][1].update(base="0x0000000000001FFF"),
                     lambda m: m["regions"].pop(),
                     lambda m: m["regions"][0].update(size=0),
                     lambda m: m["stats"].update(region_metadata_complete=False),
                     lambda m: m["region_query"].update(finished_us=11),
                     lambda m: m["regions"][0].update(win32=None)]
        for mutate in mutations:
            self.meta = copy.deepcopy(original)
            mutate(self.meta)
            with self.subTest(mutation=mutate):
                with self.assertRaises(ValueError):
                    self.publish().verify()
                self.rust(False)


if __name__ == "__main__":
    unittest.main()
