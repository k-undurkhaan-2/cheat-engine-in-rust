"""Streaming reader for CER snapshot formats 1 through 3; Python 3.11+, standard library only.

Addresses are hex strings in interchange records; bytes/valid are hexadecimal,
with one 00/01 validity byte per payload byte. No process APIs are used.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import struct
from bisect import bisect_right
from contextlib import ExitStack
from pathlib import Path

MAX_JSON = 16 * 1024 * 1024
NONE = (1 << 64) - 1
TYPES = ("u8", "i8", "u16", "i16", "u32", "i32", "u64", "i64", "f32", "f64", "utf8", "utf16", "bytes")
FORMATS = dict(zip(TYPES[:10], ("B", "b", "H", "h", "I", "i", "Q", "q", "f", "d")))


def _json(path):
    if path.stat().st_size > MAX_JSON:
        raise ValueError("JSON metadata exceeds 16 MiB")
    return json.loads(path.read_text(encoding="utf-8"))


def _member(root, name):
    if not name or name in (".", "..") or any(c in name for c in "/\\:"):
        raise ValueError("invalid snapshot member")
    path = root / name
    if path.is_symlink() or not path.exists():
        raise ValueError("missing or symbolic snapshot member")
    return path


def _lines(file):
    while line := file.readline(MAX_JSON + 1):
        if len(line) > MAX_JSON:
            raise ValueError("JSONL row exceeds 16 MiB")
        yield json.loads(line)


def _read(file, length):
    data = file.read(length)
    if len(data) != length:
        raise ValueError("truncated snapshot data")
    return data


def _valid(mask, length):
    if len(mask) != (length + 7) // 8 or length % 8 and mask[-1] >> (length % 8):
        raise ValueError("invalid validity bitmap")
    return bytes((mask[i // 8] >> (i % 8)) & 1 for i in range(length))


def decode(value_type, data, valid):
    """Return None for any invalid byte; never treat a hole as numeric zero."""
    if len(data) != len(valid) or not all(valid):
        return None
    if value_type in FORMATS:
        return struct.unpack("<" + FORMATS[value_type], data)[0]
    if value_type == "utf8":
        return data.decode("utf-8", errors="replace")
    if value_type == "utf16":
        return data.decode("utf-16-le", errors="replace")
    return data.hex()


class Dataset:
    def __init__(self, directory):
        self.root = Path(directory).resolve()
        self.manifest = _json(_member(self.root, "manifest.json"))
        if self.manifest["version"] not in (1, 2, 3) or self.manifest["identity"]["pointer_width"] not in (4, 8):
            raise ValueError("unsupported snapshot format")

    def directory(self, frame):
        return _member(self.root, self.manifest["frames"][frame]["directory"])

    def frame(self, frame):
        ref = self.manifest["frames"][frame]
        path = _member(self.directory(frame), "frame.json")
        if path.stat().st_size > MAX_JSON:
            raise ValueError("frame metadata exceeds 16 MiB")
        with path.open("rb") as file:
            actual = hashlib.file_digest(file, "sha256").hexdigest()
        if actual != ref["sha256"]:
            raise ValueError("frame metadata checksum mismatch")
        meta = _json(path)
        request = self.manifest["request"]
        if (meta["version"] != self.manifest["version"] or meta["index"] != frame or meta["mode"] != request["mode"]
                or meta["sampling"] != request["sampling"] or not 0 < meta["chunk_size"] <= MAX_JSON):
            raise ValueError("invalid frame metadata")
        if meta["version"] < 3:
            meta["region_query"] = None
            meta["stats"]["region_metadata_complete"] = None
            for region in meta["regions"]:
                region.pop("win32", None)
                if meta["version"] == 1:
                    region["copy_on_write"] = None
        return meta

    def window_regions(self, frame, address, length):
        """Return full regions, clipped query gaps, and nullable metadata completeness."""
        limit = (1 << 32) if self.manifest["identity"]["pointer_width"] == 4 else NONE
        if (address < 0 or length < 0 or address + length > NONE
                or length != 0 and address + length > limit):
            raise ValueError("window range overflow")
        return _window_regions(self.frame(frame), address, length)

    def iter_blocks(self, frame):
        meta = self.frame(frame)
        root = self.directory(frame)
        previous_end = data_end = valid_end = 0
        with _member(root, "blocks.jsonl").open("rb") as index, \
                _member(root, "data.bin").open("rb") as data, \
                _member(root, "valid.bin").open("rb") as valid:
            for block in _lines(index):
                base, length = int(block["base"], 16), block["length"]
                if (not 0 < length <= meta["chunk_size"] or base < previous_end or base + length > NONE
                        or block["data_offset"] != data_end or block["valid_offset"] != valid_end):
                    raise ValueError("invalid block bounds/order")
                payload = _read(data, length)
                flags = _valid(_read(valid, (length + 7) // 8), length)
                previous_end, data_end, valid_end = base + length, data_end + length, valid_end + (length + 7) // 8
                yield block, payload, flags
            if data.read(1) or valid.read(1):
                raise ValueError("unindexed block data")

    def iter_window(self, frame, address, length):
        """Yield bounded (address, bytes, validity) chunks, including partial reads."""
        if address < 0 or length < 0 or address + length > NONE:
            raise ValueError("window overflow")
        remaining = length
        for block, data, valid in self.iter_blocks(frame):
            base = int(block["base"], 16)
            if base + len(data) <= address:
                continue
            if remaining == 0:
                break
            if address < base:
                raise ValueError("address in uncaptured gap")
            offset = address - base
            size = min(remaining, len(data) - offset)
            yield address, data[offset:offset + size], valid[offset:offset + size]
            remaining -= size
            address += size
        if remaining:
            raise ValueError("address outside captured blocks")

    def read_window(self, frame, address, length):
        if length > MAX_JSON:
            raise ValueError("use iter_window for more than 16 MiB")
        data, valid = bytearray(), bytearray()
        for _, chunk, flags in self.iter_window(frame, address, length):
            data.extend(chunk)
            valid.extend(flags)
        return bytes(data), bytes(valid)

    def iter_samples(self, frame):
        meta = self.frame(frame)
        root = self.directory(frame)
        selection = self.directory(0 if meta["sampling"] == "fixed" else frame)
        if meta["mode"] == "exact-pool":
            scan = meta["scan"]
            width, ty = scan["width"], scan["value_type"]
            if not 0 < width <= meta["chunk_size"] or scan["query"]["mode"] != "exact":
                raise ValueError("invalid pool metadata")
            if ty in FORMATS and struct.calcsize(FORMATS[ty]) != width:
                raise ValueError("pool type/width mismatch")
            previous = -1
            with ExitStack() as stack:
                file = stack.enter_context(_member(root, "pool.bin").open("rb"))
                discovery = stack.enter_context(_member(selection, "discovery.bin").open("rb")) if meta["sampling"] == "fixed" else None
                while first := file.read(1):
                    address = struct.unpack("<Q", first + _read(file, 7))[0]
                    if address <= previous or address + width > NONE:
                        raise ValueError("invalid pool address order")
                    previous = address
                    data = _read(file, width)
                    valid = _valid(_read(file, (width + 7) // 8), width)
                    matched = _read(file, 1)[0]
                    if matched not in (0, 1, 2) or (matched == 0) == bool(all(valid)):
                        raise ValueError("invalid match/validity flag")
                    sample = self._sample(f"address:{address:016X}:{TYPES.index(ty):02}", address, ty, data, valid,
                                          None if matched == 0 else matched == 2, address, width)
                    source = {"kind": "scan", "sampled_us": scan["finished_us"] if meta["sampling"] == "rediscover" else meta["finished_us"]}
                    if discovery:
                        if struct.unpack("<Q", _read(discovery, 8))[0] != address:
                            raise ValueError("seed sample address mismatch")
                        source.update(discovery_bytes=_read(discovery, width).hex(), discovery_started_us=scan["started_us"], discovery_finished_us=scan["finished_us"])
                    sample["source"] = source
                    yield sample
            return
        if meta["mode"] == "memory-regions":
            for block, data, valid in self.iter_blocks(frame):
                address = int(block["base"], 16)
                sample = self._sample(f"block:{address:016X}", address, "bytes", data, valid, None, address, len(data))
                sample["source"] = block
                if meta["version"] >= 3:
                    sample.update(_window_regions(meta, address, len(data)))
                yield sample
            return
        previous = None
        cursor = _WindowCursor(self, frame)
        with ExitStack() as stack:
            stack.callback(lambda: cursor.blocks.close())
            index = stack.enter_context(_member(selection, "selection.bin").open("rb"))
            sources = stack.enter_context(_member(selection, "sources.jsonl").open("rb"))
            discovery = stack.enter_context(_member(selection, "discovery.bin").open("rb")) if meta["scan"] else None
            for first in iter(lambda: index.read(1), b""):
                row = struct.unpack("<6Q", first + _read(index, 47))
                address, ty, width, source, start, length = row
                if previous is not None and row < previous or not 0 < width <= meta["chunk_size"] or ty >= len(TYPES):
                    raise ValueError("invalid selection")
                previous = row
                if TYPES[ty] in FORMATS and struct.calcsize(FORMATS[TYPES[ty]]) != width:
                    raise ValueError("selection type/width mismatch")
                if source == NONE:
                    key = f"address:{address:016X}:{ty:02}"
                    description = {"kind": "scan"}
                else:
                    sources.seek(source)
                    description = next(_lines(sources))
                    key = description["key"]
                if discovery:
                    if struct.unpack("<Q", _read(discovery, 8))[0] != address:
                        raise ValueError("seed sample address mismatch")
                    description.update(discovery_bytes=_read(discovery, width).hex(), discovery_started_us=meta["scan"]["started_us"], discovery_finished_us=meta["scan"]["finished_us"])
                if address == NONE:
                    if length:
                        raise ValueError("invalid unresolved selection")
                    data = valid = bytes(width)
                else:
                    if start > address or start + length > NONE or address + width > start + length:
                        raise ValueError("value outside window")
                    data, valid = cursor.read(address, width)
                result = self._sample(key, address, TYPES[ty], data, valid, None, start, length)
                result["source"] = description
                if meta["version"] >= 3:
                    result.update(_window_regions(meta, start, length))
                yield result

    @staticmethod
    def _sample(key, address, ty, data, valid, matches, start, length):
        value = decode(ty, data, valid)
        return {"key": key, "address": f"0x{address:016X}", "value_type": ty,
                "bytes": data.hex(), "valid": valid.hex(), "value": None if value is None else str(value),
                "matches": matches, "window_start": f"0x{start:016X}", "window_length": length}

    def verify(self):
        for index in range(len(self.manifest["frames"])):
            meta = self.frame(index)
            names = set()
            for entry in meta["files"]:
                if entry["name"] in names:
                    raise ValueError("duplicate member")
                names.add(entry["name"])
                path = _member(self.directory(index), entry["name"])
                with path.open("rb") as file:
                    digest = hashlib.file_digest(file, "sha256").hexdigest()
                if path.stat().st_size != entry["bytes"] or digest != entry["sha256"]:
                    raise ValueError("snapshot checksum/length mismatch")
            required = {"pool.bin"} if meta["mode"] == "exact-pool" else {"data.bin", "valid.bin", "blocks.jsonl"}
            if meta["sampling"] == "fixed" and index == 0 or meta["sampling"] == "rediscover" and meta["mode"] != "exact-pool":
                required.update(("selection.bin", "sources.jsonl"))
            if meta["scan"] and (meta["sampling"] == "rediscover" or index == 0):
                required.add("scan-blocks.jsonl")
                if meta["sampling"] == "fixed" or meta["mode"] == "candidate-windows":
                    required.add("discovery.bin")
            if meta["mode"] == "exact-pool":
                required.add("reads.jsonl")
            if not required <= names:
                raise ValueError("missing file manifest")
            records = valid_records = matching = 0
            for sample in self.iter_samples(index):
                records += 1
                valid_records += sample["value"] is not None
                matching += sample["matches"] is True
            stats = meta["stats"]
            if (records, valid_records, matching) != (stats["records"], stats["valid_records"], stats["matching_records"]):
                raise ValueError("record statistics mismatch")
            if meta["mode"] != "exact-pool":
                total = readable = 0
                for _, data, valid in self.iter_blocks(index):
                    total += len(data)
                    readable += sum(valid)
                if (total, readable) != (stats["requested_bytes"], stats["readable_bytes"]):
                    raise ValueError("block statistics mismatch")
            self._verify_regions(index, meta)
        return {"verified": True, "frames": len(self.manifest["frames"])}

    def _verify_regions(self, frame, meta):
        if meta["version"] < 3:
            return
        query, complete = meta.get("region_query"), meta["stats"].get("region_metadata_complete")
        if meta["mode"] == "exact-pool":
            if query is not None or complete is not None:
                raise ValueError("exact pools do not have region observations")
            return
        if (query is None or type(complete) is not bool or not
                meta["started_us"] <= query["started_us"] <= query["finished_us"] <= meta["finished_us"]):
            raise ValueError("invalid region query metadata or times")
        width = self.manifest["identity"]["pointer_width"]
        limit = (1 << 32) if width == 4 else NONE
        regions, errors = meta["regions"], query["errors"]
        bounds, gaps = [], []
        previous = 0
        for region in regions:
            if type(region["size"]) is not int:
                raise ValueError("invalid region size")
            start, end = int(region["base"], 16), int(region["base"], 16) + region["size"]
            if not previous <= start < end <= limit:
                raise ValueError("invalid region bounds/order")
            previous = end
            _validate_win32(region, width)
            bounds.append((start, end))
        previous = 0
        for error in errors:
            start, end = int(error["start"], 16), int(error["end"], 16)
            query_address = int(error["query_address"], 16)
            if (not previous <= start < end <= limit or not 0 <= query_address <= start
                    or not error["reason"] or (error["win32_code"] is not None and
                    (type(error["win32_code"]) is not int or not 0 <= error["win32_code"] <= 0xFFFFFFFF))):
                raise ValueError("invalid region query gap")
            previous = end
            i = bisect_right(bounds, start, key=lambda r: r[1])
            if i < len(bounds) and bounds[i][0] < end:
                raise ValueError("region query gap overlaps an observed region")
            gaps.append((start, end))
        used, gap_coverage = [False] * len(bounds), [0] * len(gaps)
        selection = self.directory(0 if meta["sampling"] == "fixed" else frame)
        unresolved, previous = False, 0
        with _member(selection, "selection.bin").open("rb") as file:
            while first := file.read(1):
                address, _, _, _, start, length = struct.unpack("<6Q", first + _read(file, 47))
                if address == NONE:
                    unresolved = True
                    continue
                end = start + length
                if not previous <= start < end <= limit:
                    raise ValueError("invalid region selection")
                previous = start
                at = start
                i = bisect_right(bounds, at, key=lambda r: r[1])
                j = bisect_right(gaps, at, key=lambda r: r[1])
                while at < end:
                    if i < len(bounds) and bounds[i][0] <= at < bounds[i][1]:
                        used[i] = True
                        at = min(end, bounds[i][1])
                        i += 1
                    elif j < len(gaps) and gaps[j][0] <= at < gaps[j][1]:
                        covered = max(gap_coverage[j], gaps[j][0])
                        if at > covered:
                            raise ValueError("region query gap includes unselected bytes")
                        at = min(end, gaps[j][1])
                        gap_coverage[j] = max(covered, at)
                        j += 1
                    else:
                        raise ValueError("selected window has unaccounted region metadata")
        if (not all(used) or any(coverage != gap[1] for gap, coverage in zip(gaps, gap_coverage))
                or complete != (not errors and not unresolved)):
            raise ValueError("region metadata coverage/completeness mismatch")


def _validate_win32(region, width):
    raw = region.get("win32")
    if raw is None:
        raise ValueError("missing Win32 region metadata")
    if (any(type(region[field]) is not bool for field in ("readable", "writable", "executable"))
            or region.get("copy_on_write") is not None and type(region["copy_on_write"]) is not bool):
        raise ValueError("invalid derived region attributes")
    for field in ("state", "protect", "type", "allocation_protect", "valid_fields"):
        if type(raw[field]) is not int or not 0 <= raw[field] <= 0xFFFFFFFF:
            raise ValueError("invalid Win32 field")
    allocated = raw["state"] in (0x1000, 0x2000)
    committed = raw["state"] == 0x1000
    expected = 1 | ((4 | 8 | (16 if raw["allocation_protect"] else 0)) if allocated else 0) | (2 if committed else 0)
    allocation = int(raw["allocation_base"], 16)
    if (raw["valid_fields"] != expected or not 0 <= allocation <= NONE or allocated and
            (allocation > int(region["base"], 16) or width == 4 and allocation >= 1 << 32)):
        raise ValueError("invalid Win32 region validity or allocation base")
    protect = raw["protect"] & 255
    derived = (committed and not raw["protect"] & 0x100 and protect in (2, 4, 8, 32, 64, 128),
               committed and protect in (4, 8, 64, 128), committed and protect in (16, 32, 64, 128),
               protect in (8, 128) if committed else None,
               {0x20000: "Private", 0x40000: "Mapped", 0x1000000: "Image"}.get(raw["type"], "Unknown") if allocated else "Unknown")
    if (region["readable"], region["writable"], region["executable"], region.get("copy_on_write"), region["kind"]) != derived:
        raise ValueError("region attributes disagree with Win32 metadata")


def _window_regions(meta, address, length):
    result = {"regions": [], "region_query_errors": [], "region_metadata_complete": None}
    query = meta.get("region_query")
    if query is None:
        return result
    if address == NONE and length == 0:
        result["region_metadata_complete"] = False
        return result
    end, covered = address + length, address
    if end > NONE:
        raise ValueError("window range overflow")
    if length:
        regions = meta["regions"]
        first = bisect_right(regions, address, key=lambda r: int(r["base"], 16) + r["size"])
        for index in range(first, len(regions)):
            region = regions[index]
            base = int(region["base"], 16)
            if base >= end:
                break
            result["regions"].append(region)
            if base <= covered:
                covered = max(covered, min(end, base + region["size"]))
        for error in query["errors"]:
            start, high = int(error["start"], 16), int(error["end"], 16)
            if start < end and high > address:
                result["region_query_errors"].append(dict(error, start=f"0x{max(start, address):016X}", end=f"0x{min(high, end):016X}"))
    result["region_metadata_complete"] = covered == end and not result["region_query_errors"]
    return result


class _WindowCursor:
    """Keep only one decoded block while streaming sorted candidate addresses."""
    def __init__(self, dataset, frame):
        self.dataset, self.frame = dataset, frame
        self.blocks = iter(dataset.iter_blocks(frame))
        self.current = None

    def read(self, address, length):
        if self.current and address < int(self.current[0]["base"], 16):
            self.blocks.close()
            self.blocks = iter(self.dataset.iter_blocks(self.frame))
            self.current = None
        result, flags = bytearray(), bytearray()
        while length:
            while self.current is None or address >= int(self.current[0]["base"], 16) + len(self.current[1]):
                self.current = next(self.blocks, None)
                if self.current is None:
                    raise ValueError("address outside captured blocks")
            block, data, valid = self.current
            offset = address - int(block["base"], 16)
            if offset < 0:
                raise ValueError("address in uncaptured gap")
            size = min(length, len(data) - offset)
            result.extend(data[offset:offset + size])
            flags.extend(valid[offset:offset + size])
            address += size
            length -= size
        return bytes(result), bytes(flags)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=("info", "verify", "samples"))
    parser.add_argument("directory")
    parser.add_argument("--frame", type=int, default=0)
    parser.add_argument("--limit", type=int, default=100)
    args = parser.parse_args()
    dataset = Dataset(args.directory)
    if args.command == "info":
        print(json.dumps(dataset.frame(args.frame), ensure_ascii=False, indent=2))
    elif args.command == "verify":
        print(json.dumps(dataset.verify()))
    else:
        for i, sample in enumerate(dataset.iter_samples(args.frame)):
            if i >= args.limit:
                break
            print(json.dumps(sample, ensure_ascii=False))


if __name__ == "__main__":
    main()
