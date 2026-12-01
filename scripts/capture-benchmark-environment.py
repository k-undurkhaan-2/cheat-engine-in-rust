"""Capture Windows benchmark metadata without modifying machine settings."""
import argparse
import ctypes
from datetime import datetime
import json
import os
from pathlib import Path
import platform
import subprocess
import winreg


class MemoryStatus(ctypes.Structure):
    _fields_ = [("length", ctypes.c_uint32), ("load", ctypes.c_uint32)] + [
        (name, ctypes.c_uint64) for name in (
            "total_physical", "available_physical", "total_pagefile",
            "available_pagefile", "total_virtual", "available_virtual",
            "available_extended_virtual",
        )
    ]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    memory = MemoryStatus()
    memory.length = ctypes.sizeof(memory)
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    if not kernel.GlobalMemoryStatusEx(ctypes.byref(memory)):
        raise ctypes.WinError(ctypes.get_last_error())
    with winreg.OpenKey(winreg.HKEY_LOCAL_MACHINE, r"HARDWARE\DESCRIPTION\System\CentralProcessor\0") as key:
        cpu = winreg.QueryValueEx(key, "ProcessorNameString")[0]
    report = {
        "captured_at": datetime.now().astimezone().isoformat(),
        "cpu_name": cpu, "logical_processors": os.cpu_count(),
        "operating_system": platform.platform(), "architecture": platform.machine(),
        "physical_memory_bytes": memory.total_physical,
        "available_memory_bytes": memory.available_physical,
        "memory_load_percent": memory.load,
        "rustc": subprocess.check_output(["rustc", "--version"], text=True).strip(),
        "source_revision": subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip(),
        "github_run_id": os.environ.get("GITHUB_RUN_ID"),
        "github_run_attempt": os.environ.get("GITHUB_RUN_ATTEMPT"),
        "notes": "Captured before serial measurements, after baseline compilation. Available memory is a point-in-time observation, not a reserved budget. Filesystem caches are not flushed.",
    }
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
