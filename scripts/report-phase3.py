"""Summarize measured release results without hiding initial or repeated samples."""
import argparse
import json
from pathlib import Path
from statistics import median


def read(path):
    return json.loads(path.read_text(encoding="utf-8-sig"))


def scan_rows(report):
    groups={}
    for row in report["results"]:
        groups.setdefault((row["scenario"],row["size_mib"]),[]).append(row)
    return {key:{"n":len(rows),"elapsed":median(r["stats"]["elapsed_seconds"] for r in rows),"cpu":median(r["cpu_seconds"] for r in rows),"match":median(r["stats"]["worker_timings"]["match_seconds"] for r in rows),"peak":max(r["peak_working_set"] for r in rows),"disk":max(r["stats"]["peak_snapshot_bytes"] for r in rows),"read":median(r["stats"]["scanned_bytes"] for r in rows)} for key,rows in groups.items()}


def validate_features(report):
    samples=report['results']
    assert {(r['size_mib'],r['repeat']) for r in samples}=={(size,repeat) for size in (64,256,1024) for repeat in (1,2,3)}
    assert len(samples)==9
    for sample in samples:
        expected=sample['size_mib']*16
        stages={r['operation']:r for r in sample['stages']}
        assert len(stages)==len(sample['stages'])==11
        for name in ('greater-than','increased-by','rounded'):
            data=stages[name]['data']
            assert data['complete'] and data['unreadable_bytes']==0 and data['matches']>=expected
        assert stages['increased-by']['data']['matches']==expected
        data=stages['pointer-map']['data']
        assert data['complete'] and data['requested_bytes']==data['readable_bytes']==sample['size_mib']*2**20
        for name in ('pointer-scan','pointer-rescan'):
            data=stages[name]['data']
            assert data['source_complete'] and data['search_complete'] and not data['truncated']
            assert data['records']==data['matched']==expected and data['unconfirmed']==data['mismatched']==0
        for name in ('ct-batch-read','ct-batch-write'):
            assert stages[name]['data']['records']==10000
        assert stages['lua-api']['data']['calls']==100000
        assert stages['lua-api']['data']['lua_version']==report['lua_version']
        assert all(r['requested_read_bytes']>=r['transferred_read_bytes'] for r in stages.values())


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--directory",type=Path,default=Path("docs/benchmarks/phase3"))
    parser.add_argument("--output",type=Path,default=Path("docs/phase3-performance.md"))
    args=parser.parse_args(); root=args.directory
    before=read(root/"before.json"); after=read(root/"after.json")
    a=scan_rows(before);b=scan_rows(after)
    optimized=scan_rows(read(root/"optimized-after.json"))
    comparisons=(("initial paired retest","retest-before.json","retest-after.json"), ("optimized release screen","before.json","optimized-after.json"), ("final paired","final-before.json","final-after.json"), ("nine-repeat stability","stability-before.json","stability-after.json"), ("31-repeat small I/O stability","io-stability-before.json","io-stability-after.json"), ("floating-point CPU control","cpu-control-before.json","cpu-control-after.json"), ("native exact release screen","before.json","native-screen-after.json"), ("native exact paired follow-up","exact-tuned-before.json","exact-tuned-after.json"))
    latest={key:(a[key],optimized[key],"full screen") for key in a}
    for title,old_name,new_name in comparisons[2:]:
        if (root/old_name).exists() and (root/new_name).exists():
            old,new=scan_rows(read(root/old_name)),scan_rows(read(root/new_name))
            for key in old.keys() & new.keys():latest[key]=(old[key],new[key],title)
    remaining=[key for key,(old,new,_) in latest.items() if new['elapsed']>old['elapsed']*1.1]
    matching_remaining=[key for key in a if optimized[key]['match']>a[key]['match']*1.1]
    lines=["# Phase 3 performance measurements", "", "The initial implementation exposed extra work in the default candidate loop. Commit `d69de9a` moves optional address-suffix filtering out of that loop and restores direct handling of unknown/changed/unchanged predicates. This report retains the original screen, the correction, and every follow-up sample.", "", f"Latest elapsed-time comparisons above the 10% repeat threshold: **{', '.join(f'{s}/{n} MiB' for s,n in remaining) or 'none'}**. Optimized candidate-matching cells above that threshold: **{len(matching_remaining)} of {len(a)}**. These observations apply to the workloads and host below; they are not a universal throughput guarantee.", "", "## Method and limits", "", "Release builds on the same Windows host, fixed xorshift seed `5eedcafef00d1234`, four scan workers, 64/256/1024 MiB and three repetitions per full-matrix cell. The baseline is `master@4cf6246`; raw JSON/CSV preserve executable hashes, host metadata and every sample. Target setup and rescan preparation are excluded from measured scan time. OS file caches are not flushed. CPU is scanner process CPU; peak working set includes setup and is not the temporary-buffer budget.", "", "Some initial baseline samples overlapped compilation, so the original matrix is a screening result. Follow-up old/new measurements run serially on the same volume, alternate execution order within each pair, and do not overlap compilation or another test suite. Cells above the elapsed-time threshold were repeated; persistent variability in the small disk workloads prompted nine and then 31 repetitions. All earlier results remain visible. Host cache and scheduling variability limit attribution of isolated faster or slower samples to code.", "", "Short CPU samples often differ by about 0.015625 s or report zero; percentage comparisons of those values are unstable. The CPU control below also rechecks the 1 GiB floating-point workload without concurrent compilation. New-workflow measurements count actual requested/transferred target bytes; saved-result file reads are not target-process reads.", "", "## Latest comparison by workload", "", "Each row uses the latest retained evidence for that cell. Full-screen rows compare separate matrices; paired rows compare adjacent baseline/current executions. CPU values and all previous measurements remain below.", "", "| Scenario | MiB | Evidence | Repeats per side | Before s | After s | Change | Before/after CPU s |", "| --- | ---: | --- | ---: | ---: | ---: | ---: | ---: |"]
    if (root/"ci/report.md").exists():
        insert_at=lines.index("## Method and limits")
        lines[insert_at:insert_at]=["An independent [clean Windows runner comparison](benchmarks/phase3/ci/report.md) repeats the baseline/current full scan matrices and paired follow-ups after compilation finishes. Its adjacent raw files and environment metadata are retained separately from this implementation-host history. Use that report to assess the remaining local elapsed-time flags under a fresh runner's memory conditions.", ""]
    if (root/"exact-tuned-after.json").exists():
        old=scan_rows(read(root/"exact-tuned-before.json"))[('exact-f32',1024)]
        new=scan_rows(read(root/"exact-tuned-after.json"))[('exact-f32',1024)]
        insert_at=lines.index("## Method and limits")
        lines[insert_at:insert_at]=[f"The additional 1 GiB native-f32 CPU control prompted `9c25059`, which selects native exact matching once per block and directly reuses the existing typed comparator. Its paired follow-up measures CPU {old['cpu']:.4f} s to {new['cpu']:.4f} s ({(new['cpu']/old['cpu']-1)*100:+.1f}%), elapsed {old['elapsed']:.4f} s to {new['elapsed']:.4f} s ({(new['elapsed']/old['elapsed']-1)*100:+.1f}%), and summed matching time {old['match']:.4f} s to {new['match']:.4f} s. Both the triggering measurements and this follow-up are retained below.", ""]
    if (root/"environment.json").exists():
        environment=read(root/"environment.json")
        insert_at=lines.index("## Method and limits")+2
        memory=f", {environment['physical_memory_gib']:.2f} GiB usable physical RAM" if 'physical_memory_gib' in environment else ''
        lines[insert_at:insert_at]=[f"Host: {environment['cpu_name']}, {environment['logical_processors']} logical processors{memory}, {environment['operating_system']} {environment['architecture']}; `{environment['rustc']}`. Source/temporary files use volume `{environment['measurement_volume']}`. See [environment metadata](benchmarks/phase3/environment.json); available RAM, clock/thermal state and caches were not fixed.", ""]
    for key,(old,new,evidence) in latest.items():
        lines.append(f"| {key[0]} | {key[1]} | {evidence} | {old['n']} / {new['n']} | {old['elapsed']:.4f} | {new['elapsed']:.4f} | {(new['elapsed']/old['elapsed']-1)*100:+.1f}% | {old['cpu']:.3f} / {new['cpu']:.3f} |")
    lines += ["", "## Initial implementation before tuning", "", "| Scenario | MiB | Before median s | After median s | Change | Before/after CPU s | After peak MiB | Peak files MiB |", "| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |"]
    regressions=[]
    for key in a:
        x,y=a[key],b[key]; change=(y["elapsed"]/x["elapsed"]-1)*100
        if change>10:regressions.append(key)
        lines.append(f"| {key[0]} | {key[1]} | {x['elapsed']:.4f} | {y['elapsed']:.4f} | {change:+.1f}% | {x['cpu']:.3f} / {y['cpu']:.3f} | {y['peak']/2**20:.1f} | {y['disk']/2**20:.1f} |")
    lines += ["", "All samples must have complete coverage, zero unreadable bytes and the expected result count; the measurement script rejects a sample otherwise. Raw scan `scanned_bytes` counts selected source bytes. The phase 3 worker additionally counts actual read requests and transferred bytes, including retry/overlap reads.", "", f"Initial cells above the 10% repeat threshold: {', '.join(f'{s}/{n} MiB' for s,n in regressions) or 'none'}.", ""]
    for suffix, old_name, new_name in comparisons:
        old=root/old_name; new=root/new_name
        if old.exists() and new.exists():
            x,y=scan_rows(read(old)),scan_rows(read(new));lines += [f"## {suffix.capitalize()} comparison", "", f"Evidence: [{old_name}](benchmarks/phase3/{old_name}), [{new_name}](benchmarks/phase3/{new_name}).", "", "| Scenario | MiB | Before s | After s | Change | Before/after CPU s |", "| --- | ---: | ---: | ---: | ---: | ---: |"]
            for key in x:
                if key in y:
                    lines.append(f"| {key[0]} | {key[1]} | {x[key]['elapsed']:.4f} | {y[key]['elapsed']:.4f} | {(y[key]['elapsed']/x[key]['elapsed']-1)*100:+.1f}% | {x[key]['cpu']:.3f} / {y[key]['cpu']:.3f} |")
            lines.append("")
    if (root/"optimized-after.json").exists():
        optimized=scan_rows(read(root/"optimized-after.json"))
        lines += ["## Candidate matching phase", "", "These are summed worker wall times, not process CPU. They separate candidate evaluation from source reads and snapshot I/O. The initial implementation and the optimized release are both retained.", "", "| Scenario | MiB | Baseline s | Initial s | Optimized s | Change from baseline |", "| --- | ---: | ---: | ---: | ---: | ---: |"]
        for key in a:
            lines.append(f"| {key[0]} | {key[1]} | {a[key]['match']:.4f} | {b[key]['match']:.4f} | {optimized[key]['match']:.4f} | {(optimized[key]['match']/a[key]['match']-1)*100:+.1f}% |")
        lines.append("")
    lines += ["## Original scan resource envelope", "", "Maximum peaks from each three-repeat full screen; selected bytes are per sample. Raw reports retain the resources for all paired follow-ups as well.", "", "| Scenario | MiB | Before/optimized peak process MiB | Before/optimized peak files MiB | Selected bytes |", "| --- | ---: | ---: | ---: | ---: |"]
    for key in a:
        old,new=a[key],optimized[key]
        lines.append(f"| {key[0]} | {key[1]} | {old['peak']/2**20:.1f} / {new['peak']/2**20:.1f} | {old['disk']/2**20:.1f} / {new['disk']/2**20:.1f} | {int(new['read'])} |")
    lines.append("")
    api_rows=[]
    for version in ("53","54"):
        path=root/f"features-lua{version}.json"
        if not path.exists():continue
        groups={}
        feature_report=read(path)
        validate_features(feature_report)
        for sample in feature_report["results"]:
            for row in sample["stages"]:groups.setdefault((row["operation"],sample["size_mib"]),[]).append(row)
        lines += [f"## Lua {version[0]}.{version[1]} / new workflows", "", f"Evidence: [{path.name}](benchmarks/phase3/{path.name}), revision `{feature_report['source_revision'][:7]}`. Times are medians and peaks are maxima across three repetitions. The later native-exact loop specialization is measured separately; the new-workflow matrix retains its original executable hashes and is not relabeled as a later build.", "", "| Operation | MiB source | Median s | Median CPU s | Peak process MiB | Requested/transferred target bytes | Sampled peak files MiB |", "| --- | ---: | ---: | ---: | ---: | ---: | ---: |"]
        for (operation,size),rows in groups.items():
            lines.append(f"| {operation} | {size} | {median(r['elapsed_seconds'] for r in rows):.4f} | {median(r['cpu_seconds'] for r in rows):.3f} | {max(r['peak_working_set'] for r in rows)/2**20:.1f} | {int(median(r.get('requested_read_bytes',0) for r in rows))} / {int(median(r.get('transferred_read_bytes',0) for r in rows))} | {max(r.get('sampled_peak_disk_bytes',0) for r in rows)/2**20:.1f} |")
            if operation=='lua-api':api_rows.append((version,size,median(r['elapsed_seconds'] for r in rows)*10,median(r['cpu_seconds'] for r in rows)*10))
        lines.append("")
    lines += ["The CT batch write stage grows with the target allocation size in this harness even though each batch still writes 10000 four-byte values. Table parsing is outside that stage, the derived record index is reused, and CT batch reads remain much shorter. The measurement includes real `WriteProcessMemory` calls and does not separate their Windows-internal costs; this source-size effect must not be attributed to the selected Lua interpreter. The raw values are retained rather than normalized away.", "", "## Lua API cost", "", "Microseconds per call, dividing each median 100000-call sample. This includes the Lua loop, binding and actual four-byte target read, not interpreter-only overhead.", "", "| Lua | MiB source | Elapsed microseconds/call | CPU microseconds/call |", "| --- | ---: | ---: | ---: |"]
    for version,size,elapsed,cpu in api_rows:lines.append(f"| {version[0]}.{version[1]} | {size} | {elapsed:.3f} | {cpu:.3f} |")
    lines += ["", "## Separate combinatorial pointer case", "", "The [combinations.json](benchmarks/phase3/combinations.json) workload connects eight pointer slots with depth eight. The independent expected count is `sum(P(8,k), k=1..8) = 109600`; the second run explicitly caps results at 1000 and must report truncation. Both directories are verified. These single-run startup-inclusive CPU/wall measurements are kept separate from the three-repeat normal workload.", ""]
    if (root/"combinations.json").exists():
        lines += ["| Search | Paths | Truncated | Elapsed s | CPU s | Peak process MiB | Logical result MiB |", "| --- | ---: | --- | ---: | ---: | ---: | ---: |"]
        for row in read(root/"combinations.json")["results"]:
            report=row['data']['result']['report']
            lines.append(f"| {'Full' if row['max_results'] is None else 'Explicit cap'} | {report['records']} | {str(report['truncated']).lower()} | {row['elapsed_seconds']:.4f} | {row['cpu_seconds']:.3f} | {row['peak_working_set']/2**20:.1f} | {report['file_bytes']/2**20:.2f} |")
        lines.append("")
    lines += ["## Interpretation and reproduction", "", "The normal pointer workload reads every source byte but samples pointer slots at 4096-byte alignment, with one known result per 64 KiB and depth one. It measures index construction and validation with a controlled result count, not default pointer-width-aligned dense capture or arbitrary deep process graphs. Pointer extraction/search currently use a single streaming worker within the maximum-four-worker configuration; sorting and caches use the 256 MiB budget and 1 MiB input blocks. Scan pagination uses 1000 pages of up to 128 records (sequential and dispersed offsets), CT batches use 10000 records, and each Lua API sample performs 100000 reads. Peak working set is a lifetime high-water mark, so later stages inherit earlier peaks. File peaks are sampled every 20 ms and may miss shorter peaks; pointer metadata separately reports a conservative staging upper bound. Files from earlier stages remain included until their owning object is dropped. Setup between stages is excluded, so stage times do not sum to total harness wall time.", "", "Retain the baseline release before changing its source; build both final backends with `scripts/package.ps1`. Run measurements serially without other build/test jobs. The commands below write fresh evidence under `target/benchmarks`, preserving the checked-in samples.", "", "```powershell", ".\\scripts\\measure-scans.ps1 -Executable <baseline-cer.exe> -Scenarios exact,exact-f32,unknown,changed,dense -Output target/benchmarks/before.json", ".\\scripts\\measure-scans.ps1 -Executable target/dist/cer/cer.exe -Scenarios exact,exact-f32,unknown,changed,dense -Output target/benchmarks/after.json", ".\\scripts\\measure-scan-comparison.ps1 -BeforeExecutable <baseline-cer.exe> -BeforeReport target/benchmarks/before.json -AfterReport target/benchmarks/after.json -OutputPrefix target/benchmarks/paired", ".\\scripts\\measure-scan-comparison.ps1 -BeforeExecutable <baseline-cer.exe> -AdditionalCells unknown:64,dense:64 -OnlyAdditionalCells -Repeats 31 -OutputPrefix target/benchmarks/io-stability", ".\\scripts\\measure-phase3.ps1 -LuaVersion 5.3 -Output target/benchmarks/features-lua53.json", ".\\scripts\\measure-phase3.ps1 -LuaVersion 5.4 -Output target/benchmarks/features-lua54.json", "python scripts/measure-pointer-combinations.py --output target/benchmarks/combinations.json", "python scripts/report-phase3.py  # regenerate from checked-in evidence", "```", "", "Raw evidence: [benchmark files](benchmarks/phase3/). The scripts check command success, original-scan completeness/readability and known result counts. Functional correctness and interrupted publication have separate tests; performance samples do not replace those tests."]
    args.output.write_text("\n".join(lines)+"\n",encoding="utf-8")
    print(json.dumps({"initial_above_ten_percent":regressions,"latest_above_ten_percent":remaining,"matching_above_ten_percent":matching_remaining,"report":str(args.output)}))


if __name__=="__main__":main()
