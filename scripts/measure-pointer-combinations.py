"""Separate bounded combinatorial pointer workload; never mix with normal throughput."""
import argparse
import ctypes
from ctypes import wintypes
import json
import hashlib
import math
from pathlib import Path
import subprocess
import tempfile
import time


class Counters(ctypes.Structure):
    _fields_ = [("cb", wintypes.DWORD), ("page_faults", wintypes.DWORD)] + [(name, ctypes.c_size_t) for name in ("peak_working_set", "working_set", "peak_paged_pool", "paged_pool", "peak_nonpaged_pool", "nonpaged_pool", "pagefile", "peak_pagefile")]


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cer",type=Path,default=Path("target/dist/cer/cer.exe"))
    parser.add_argument("--output",type=Path,default=Path("target/benchmarks/phase3-combinations.json"))
    args=parser.parse_args(); exe=args.cer.resolve()
    kernel=ctypes.WinDLL("kernel32",use_last_error=True); psapi=ctypes.WinDLL("psapi",use_last_error=True)
    kernel.GetProcessTimes.argtypes=[wintypes.HANDLE]+[ctypes.POINTER(wintypes.FILETIME)]*4
    psapi.GetProcessMemoryInfo.argtypes=[wintypes.HANDLE,ctypes.POINTER(Counters),wintypes.DWORD]
    def run(*command,pid=None):
        start=time.perf_counter()
        process=subprocess.Popen([str(exe),"--json"]+(["--pid",str(pid)] if pid else [])+list(map(str,command)),stdout=subprocess.PIPE,stderr=subprocess.PIPE,text=True)
        out,err=process.communicate(timeout=300)
        assert process.returncode==0,(command,out,err)
        elapsed=time.perf_counter()-start
        times=[wintypes.FILETIME() for _ in range(4)]; counters=Counters();counters.cb=ctypes.sizeof(counters)
        assert kernel.GetProcessTimes(int(process._handle),*[ctypes.byref(t) for t in times])
        assert psapi.GetProcessMemoryInfo(int(process._handle),ctypes.byref(counters),counters.cb)
        cpu=sum((t.dwHighDateTime<<32)|t.dwLowDateTime for t in times[2:])/1e7
        return {"elapsed_seconds":elapsed,"cpu_seconds":cpu,"peak_working_set":counters.peak_working_set,"data":json.loads(out)}
    target=subprocess.Popen([str(exe.with_name("cer-test-target.exe"))],stdin=subprocess.PIPE,stdout=subprocess.PIPE,text=True)
    try:
        info=json.loads(target.stdout.readline()); base=info["base"]; width=info["pointer_width"]
        for i in range(8):run("write",f"{base+i*width:X}","u64",base,pid=info["pid"])
        with tempfile.TemporaryDirectory(dir="target") as temporary:
            root=Path(temporary).resolve(); graph=root/"graph.cerptrmap"
            capture=run("pointer","map",graph,"--start",f"{base:X}","--end",f"{base+8*width:X}",pid=info["pid"])
            results=[]
            for cap in (None,1000):
                output=root/("full.cerptr" if cap is None else "limited.cerptr")
                command=["pointer","scan",f"{base+4096:X}",output,"--map",graph,"--max-depth",8,"--max-offset",4096]
                if cap is not None:command += ["--max-results",cap]
                row=run(*command); row["max_results"]=cap
                report=row["data"]["result"]["report"]
                expected=sum(math.factorial(8)//math.factorial(8-depth) for depth in range(1,9)) if cap is None else cap
                assert report["records"]==expected and report["truncated"]==(cap is not None),report
                results.append(row)
                run("pointer","verify",output)
            args.output.parent.mkdir(parents=True,exist_ok=True)
            args.output.write_text(json.dumps({"schema_version":1,"source_revision":subprocess.check_output(['git','rev-parse','HEAD'],text=True).strip(),"executable_sha256":hashlib.sha256(exe.read_bytes()).hexdigest(),"slots":8,"depth":8,"expected_complete_paths":109600,"notes":"All eight slots point to base; offsets 0..4096 connect every slot and the final target. Path-local cycle prevention yields sum(P(8,k)), k=1..8. Separate from ordinary pointer throughput. CPU/peak working set cover the full CLI process, including startup. Map source contains 64 bytes.","capture":capture,"results":results},indent=2),encoding="utf-8")
    finally:
        target.terminate();target.wait(timeout=10);target.stdin.close();target.stdout.close()
    print(args.output)


if __name__=="__main__":main()
