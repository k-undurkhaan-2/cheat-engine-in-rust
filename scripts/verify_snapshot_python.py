"""Cross-language format regression, using controlled x64/x86 fixture processes."""
import argparse
import json
import hashlib
from pathlib import Path
import subprocess
import sys
import shutil
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "sdk" / "python"))
from cer_snapshot import Dataset
from analyze import address_file, changes, features


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cer", type=Path, default=Path("target/debug/cer.exe"))
    parser.add_argument("--target", type=Path, default=Path("target/debug/cer-test-target.exe"))
    parser.add_argument("--x86-target", type=Path, default=Path("target/i686-pc-windows-msvc/debug/cer-test-target.exe"))
    args = parser.parse_args()
    compared = 0
    for executable in (args.target, args.x86_target):
        target = subprocess.Popen([str(executable)], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        try:
            info = json.loads(target.stdout.readline())
            base = info["value"]

            def cer(*command, attach=False, check=True):
                return subprocess.run([str(args.cer), "--json"] + (["--pid", str(info["pid"])] if attach else []) + list(map(str, command)), capture_output=True, text=True, check=check)

            with tempfile.TemporaryDirectory(prefix="cer-python-") as temp:
                root = Path(temp)
                for mode in ("exact-pool", "candidate-windows", "memory-regions"):
                    for sampling in ("fixed", "rediscover"):
                        cer("write", f"{base:X}", "i32", "123456", attach=True)
                        cer("write", f"{base+4:X}", "i32", "0", attach=True)
                        directory = root / f"{mode}-{sampling}.cersnap"
                        config = root / "request.json"
                        source = {"kind": "regions" if mode == "memory-regions" else "scan", "options": {"start": hex(base), "end": hex(base+8)}}
                        if mode != "memory-regions":
                            source.update(value_type="i32", query={"mode": "exact", "value": "123456"})
                        request = {"output": str(directory), "mode": mode, "sampling": sampling, "source": source}
                        if mode == "candidate-windows":
                            request.update(before=8, after=12)
                        config.write_text(json.dumps(request), encoding="utf-8")
                        cer("snapshot", "capture", "--config", config, attach=True)
                        cer("write", f"{base:X}", "i32", "--", "-2147483648", attach=True)
                        cer("write", f"{base+4:X}", "i32", "123456", attach=True)
                        cer("snapshot", "capture", "--config", config, "--append", attach=True)
                        dataset = Dataset(directory)
                        dataset.verify()
                        for frame in (0, 1):
                            output = root / "export.jsonl"
                            cer("snapshot", "export", directory, "--frame", frame, "--output", output)
                            rows = [json.loads(line) for line in output.read_text(encoding="utf-8").splitlines()]
                            rust = [row for row in rows if row["kind"] == ("block" if mode == "memory-regions" else "sample")]
                            python = list(dataset.iter_samples(frame))
                            assert len(rust) == len(python)
                            for a, b in zip(rust, python):
                                for field in ("key", "address", "value_type", "bytes", "valid", "matches", "window_start", "window_length", "source"):
                                    assert a[field] == b[field], (mode, sampling, frame, field, a[field], b[field])
                                if mode != "exact-pool":
                                    for field in ("regions", "region_query_errors", "region_metadata_complete"):
                                        assert a[field] == b[field], (mode, sampling, frame, field)
                                    assert a["region_metadata_complete"] is True
                                compared += 1
                            if mode == "candidate-windows":
                                for block in (r for r in rows if r["kind"] == "block"):
                                    raw, valid = dataset.read_window(frame, int(block["address"], 16), block["window_length"])
                                    assert raw.hex() == block["bytes"] and valid.hex() == block["valid"]
                        if mode == "exact-pool":
                            second = list(dataset.iter_samples(1))
                            assert second[0]["address"] == f"0x{base if sampling == 'fixed' else base+4:016X}"
                            assert second[0]["bytes"] == ("00000080" if sampling == "fixed" else "40e20100")
                        if mode != "memory-regions":
                            comparison = changes(dataset, 0, 1)
                            assert comparison["value_changes"] == (1 if sampling == "fixed" else 0)
                            assert comparison["added"] == (0 if sampling == "fixed" else 1)
                        if mode == "candidate-windows":
                            assert next(f for f in features(dataset, 0, 8, 12, 10) if f["offset"] == 0)["samples"] == 1
                        address_path = root / "addresses.jsonl"
                        assert address_file(dataset, 0, address_path, 10)["records"] == 1
                        assert json.loads(address_path.read_text(encoding="utf-8"))["address"] == f"0x{base:016X}"
                # Legacy payload layouts remain readable without inferred region metadata.
                for version in (1, 2):
                    legacy_root = root / f"legacy-v{version}.cersnap"
                    shutil.copytree(root / "memory-regions-fixed.cersnap", legacy_root)
                    manifest = json.loads((legacy_root / "manifest.json").read_text())
                    manifest["version"] = version
                    for reference in manifest["frames"]:
                        path = legacy_root / reference["directory"] / "frame.json"
                        frame = json.loads(path.read_text())
                        frame["version"] = version
                        frame.pop("region_query", None)
                        frame["stats"].pop("region_metadata_complete", None)
                        for region in frame["regions"]:
                            region.pop("win32", None)
                            if version == 1:
                                region.pop("copy_on_write", None)
                        payload = json.dumps(frame).encode()
                        path.write_bytes(payload)
                        reference["sha256"] = hashlib.sha256(payload).hexdigest()
                    (legacy_root / "manifest.json").write_text(json.dumps(manifest), encoding="utf-8")
                    legacy = Dataset(legacy_root)
                    legacy.verify()
                    cer("snapshot", "verify", legacy_root)
                    export = root / "legacy.jsonl"
                    cer("snapshot", "export", legacy_root, "--output", export)
                    rust = [json.loads(line) for line in export.read_text().splitlines() if json.loads(line)["kind"] == "block"]
                    assert [(r["bytes"], r["valid"]) for r in rust] == [(r["bytes"], r["valid"]) for r in legacy.iter_samples(0)]
                corrupt = Dataset(root / "exact-pool-fixed.cersnap")
                with (corrupt.directory(0) / "pool.bin").open("r+b") as file:
                    file.write(b"broken")
                try:
                    corrupt.verify()
                    raise AssertionError("Python accepted corrupted data")
                except ValueError:
                    pass
                assert cer("snapshot", "verify", corrupt.root, check=False).returncode != 0
        finally:
            target.terminate()
            target.wait(timeout=10)
            target.stdin.close()
            target.stdout.close()
    print(json.dumps({"verified": True, "architectures": ["x64", "x86"], "combinations": 12, "frames": 24, "samples_compared": compared}))


if __name__ == "__main__":
    main()
