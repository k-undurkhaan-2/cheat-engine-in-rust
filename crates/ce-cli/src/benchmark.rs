use ce_core::*;
use serde_json::{Value, json};
use std::{
    fs::File,
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};

struct CountedMemory {
    inner: Arc<ProcessSession>,
    requested: std::sync::atomic::AtomicU64,
    transferred: std::sync::atomic::AtomicU64,
}
impl MemoryAccess for CountedMemory {
    fn pid(&self) -> u32 {
        self.inner.pid()
    }
    fn creation_time(&self) -> Result<u64> {
        self.inner.creation_time()
    }
    fn pointer_width(&self) -> usize {
        self.inner.pointer_width()
    }
    fn is_alive(&self) -> bool {
        self.inner.is_alive()
    }
    fn modules(&self) -> Result<Vec<ModuleInfo>> {
        self.inner.modules()
    }
    fn query_region(&self, address: u64) -> Result<MemoryRegion> {
        self.inner.query_region(address)
    }
    fn regions(&self) -> Result<Vec<MemoryRegion>> {
        self.inner.regions()
    }
    fn write(&self, address: u64, bytes: &[u8]) -> Result<usize> {
        self.inner.write(address, bytes)
    }
    fn read_into(&self, address: u64, bytes: &mut [u8]) -> Result<usize> {
        use std::sync::atomic::Ordering::Relaxed;
        self.requested.fetch_add(bytes.len() as u64, Relaxed);
        let result = self.inner.read_into(address, bytes);
        let n = match &result {
            Ok(n) => *n,
            Err(Error::Memory { transferred, .. }) => *transferred,
            _ => 0,
        };
        self.transferred.fetch_add(n as u64, Relaxed);
        result
    }
}
struct Target {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    info: Value,
}
impl Target {
    fn start(size: usize, zero: bool) -> Result<Self> {
        let exe = std::env::current_exe()?.with_file_name("cer-test-target.exe");
        let mut command = Command::new(exe);
        command.args(["--size-mib", &size.to_string()]);
        if zero {
            command.arg("--zero");
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let input = child.stdin.take().ok_or_else(|| invalid("target stdin"))?;
        let mut output = BufReader::new(
            child
                .stdout
                .take()
                .ok_or_else(|| invalid("target stdout"))?,
        );
        let mut line = String::new();
        output.read_line(&mut line)?;
        let info =
            serde_json::from_str(&line).map_err(|e| invalid(format!("target handshake: {e}")))?;
        Ok(Self {
            child,
            input,
            output,
            info,
        })
    }
    fn command(&mut self, command: &str) -> Result<()> {
        writeln!(self.input, "{command}")?;
        self.input.flush()?;
        let mut line = String::new();
        self.output.read_line(&mut line)?;
        Ok(())
    }
}
impl Drop for Target {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
pub fn worker(size: usize, scenario: &str, workers: usize) -> Result<Value> {
    let mut target = Target::start(size, scenario == "dense")?;
    let pid = target.info["pid"]
        .as_u64()
        .ok_or_else(|| invalid("target pid"))? as u32;
    let base = target.info["base"]
        .as_u64()
        .ok_or_else(|| invalid("target base"))?;
    let length = target.info["size"]
        .as_u64()
        .ok_or_else(|| invalid("target size"))?;
    let memory = Arc::new(ProcessSession::open(pid)?);
    if scenario == "phase3" {
        return phase3_worker(size, workers, memory, base, length);
    }
    if let Some(scenario) = scenario.strip_prefix("snapshot-") {
        return snapshot_worker(size, scenario, workers, memory, base, length);
    }
    if scenario.starts_with("native-") {
        let context = ScriptContext::new(memory);
        context
            .symbols
            .write()
            .map_err(|_| invalid("symbol lock"))?
            .insert("benchmark_base".into(), base);
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/cpp/benchmark.cpp");
        let compiled = ce_native::compile(
            &source,
            ce_native::BuildProfile::Release,
            Path::new("target/native-cache"),
        )?;
        let before = ce_core::windows::resource_usage();
        let started = Instant::now();
        let (start_counter, counter_frequency) = ce_core::windows::performance_counter()?;
        let host_report = if scenario == "native-isolated" {
            Some(ce_native::run_isolated(
                &std::env::current_exe()?.with_file_name("cer-script-host.exe"),
                &compiled.dll,
                context.clone(),
                Duration::from_secs(60),
            )?)
        } else {
            ce_native::run_in_process(&compiled.dll, context.clone())?;
            None
        };
        let elapsed = started.elapsed().as_secs_f64();
        let after = ce_core::windows::resource_usage();
        let events: Vec<Value> = context
            .logs
            .lock()
            .map_err(|_| invalid("log lock"))?
            .iter()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect();
        let entry = events
            .iter()
            .find(|event| event["event"] == "entry")
            .ok_or_else(|| invalid("benchmark script did not record its entry timestamp"))?;
        let entry_counter = entry["counter"]
            .as_u64()
            .ok_or_else(|| invalid("entry counter missing"))?;
        if entry["frequency"].as_u64() != Some(counter_frequency) || entry_counter < start_counter {
            return Err(invalid("inconsistent benchmark performance counters"));
        }
        let startup_seconds = (entry_counter - start_counter) as f64 / counter_frequency as f64;
        let calls: Vec<Value> = events
            .into_iter()
            .filter(|event| event["batch"].is_number())
            .collect();
        return Ok(
            json!({"scenario":scenario,"size_mib":size,"compilation":compiled,"startup_seconds":startup_seconds,"elapsed_seconds":elapsed,"cpu_seconds":after.cpu_seconds-before.cpu_seconds,"peak_working_set":after.peak_working_set,"private_bytes":after.private_bytes,"calls":calls,"host":host_report}),
        );
    }
    let ty = match scenario {
        "dense" => ValueType::U8,
        "exact-f32" => {
            // Keep preparation outside scan timing: one f32 match per 64 KiB.
            for offset in (0..length).step_by(64 * 1024) {
                write_exact(&*memory, base + offset, &100_f32.to_le_bytes(), false)?;
            }
            ValueType::F32
        }
        _ => ValueType::U32,
    };
    let snapshot_root = std::env::current_dir()?.join("target/benchmark-snapshots");
    let mut scan = ScanSession::new(
        memory,
        ty,
        ScanOptions {
            start: base,
            end: base + length,
            workers,
            snapshot_root: snapshot_root.clone(),
            ..ScanOptions::default()
        },
    );
    let cancel = Cancellation::default();
    if scenario == "changed" {
        scan.first(ScanQuery::mode(ScanMode::Unknown), &cancel)?;
        target.command("mutate")?;
    }
    let before = ce_core::windows::resource_usage();
    let stats = match scenario {
        "exact" => scan.first(ScanQuery::exact("123456"), &cancel)?,
        "exact-f32" => scan.first(ScanQuery::exact("100"), &cancel)?,
        "unknown" => scan.first(ScanQuery::mode(ScanMode::Unknown), &cancel)?,
        "changed" => scan.next(ScanQuery::mode(ScanMode::Changed), &cancel)?,
        "dense" => scan.first(ScanQuery::exact("0"), &cancel)?,
        _ => return Err(invalid("unknown benchmark scenario")),
    };
    let after = ce_core::windows::resource_usage();
    Ok(
        json!({"scenario":scenario,"size_mib":size,"workers":workers,"snapshot_root":snapshot_root,"throughput_mib_s":length as f64/1024.0/1024.0/stats.elapsed_seconds,"cpu_seconds":after.cpu_seconds-before.cpu_seconds,"peak_working_set":after.peak_working_set,"private_bytes":after.private_bytes,"stats":stats}),
    )
}
fn phase3_worker(
    size: usize,
    workers: usize,
    memory: Arc<ProcessSession>,
    base: u64,
    length: u64,
) -> Result<Value> {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
    let memory = Arc::new(CountedMemory {
        inner: memory,
        requested: AtomicU64::new(0),
        transferred: AtomicU64::new(0),
    });
    let temp = tempfile::tempdir_in(std::env::current_dir()?.join("target"))?;
    let cancel = Cancellation::default();
    let mut rows = Vec::new();
    let mut measure = |name: &str, operation: &mut dyn FnMut() -> Result<Value>| -> Result<()> {
        let stop = Arc::new(AtomicBool::new(false));
        let peak = Arc::new(AtomicU64::new(0));
        let initial_disk_bytes = disk_bytes(temp.path());
        let monitor = {
            let stop = stop.clone();
            let peak = peak.clone();
            let root = temp.path().to_owned();
            std::thread::spawn(move || {
                while !stop.load(Relaxed) {
                    peak.fetch_max(disk_bytes(&root), Relaxed);
                    std::thread::sleep(Duration::from_millis(20));
                }
            })
        };
        let requested = memory.requested.load(Relaxed);
        let transferred = memory.transferred.load(Relaxed);
        let before = ce_core::windows::resource_usage();
        let started = Instant::now();
        let result = operation();
        let elapsed = started.elapsed().as_secs_f64();
        let after = ce_core::windows::resource_usage();
        stop.store(true, Relaxed);
        monitor
            .join()
            .map_err(|_| invalid("disk monitor panicked"))?;
        let data = result?;
        let final_disk_bytes = disk_bytes(temp.path());
        rows.push(json!({"operation":name,"elapsed_seconds":elapsed,"cpu_seconds":after.cpu_seconds-before.cpu_seconds,"peak_working_set":after.peak_working_set,"requested_read_bytes":memory.requested.load(Relaxed)-requested,"transferred_read_bytes":memory.transferred.load(Relaxed)-transferred,"initial_disk_bytes":initial_disk_bytes,"final_disk_bytes":final_disk_bytes,"sampled_peak_disk_bytes":peak.load(Relaxed).max(initial_disk_bytes).max(final_disk_bytes),"data":data}));
        Ok(())
    };
    let options = ScanOptions {
        start: base,
        end: base + length,
        workers,
        snapshot_root: temp.path().join("scan"),
        ..Default::default()
    };
    // Keep sparse paging meaningful even for the smallest fixed-seed dataset.
    for offset in (0..length).step_by(65536) {
        write_exact(
            &*memory,
            base + offset,
            &4_294_967_100_u32.to_le_bytes(),
            false,
        )?;
    }
    let mut scan = ScanSession::new(memory.clone(), ValueType::U32, options.clone());
    measure("greater-than", &mut || {
        Ok(json!(scan.first(
            ScanQuery {
                mode: ScanMode::GreaterThan,
                ..ScanQuery::exact("4294967000")
            },
            &cancel
        )?))
    })?;
    let view = scan.view()?;
    measure("sparse-pages", &mut || {
        let count = view.stats().matches;
        if count < length / 65536 {
            return Err(invalid("sparse pagination benchmark lost seeded results"));
        }
        for i in 0..1000 {
            let offset = if i < 500 {
                (i * 128) % count
            } else {
                (i * 104729) % count
            };
            std::hint::black_box(view.raw_page(offset, 128)?);
        }
        Ok(json!({"pages":1000,"records":count,"physical_read_bytes":0}))
    })?;
    drop(view);
    scan.first(ScanQuery::mode(ScanMode::Unknown), &cancel)?;
    let view = scan.view()?;
    measure("dense-pages", &mut || {
        let count = view.stats().matches;
        for i in 0..1000 {
            let offset = if i < 500 {
                i * 128
            } else {
                (i * 104729) % count
            };
            std::hint::black_box(view.raw_page(offset, 128)?);
        }
        Ok(json!({"pages":1000,"records":count,"physical_read_bytes":0}))
    })?;
    drop(view);
    for offset in (0..length).step_by(65536) {
        write_exact(&*memory, base + offset, &7_u32.to_le_bytes(), false)?;
    }
    scan.first(ScanQuery::exact("7"), &cancel)?;
    for offset in (0..length).step_by(65536) {
        write_exact(&*memory, base + offset, &8_u32.to_le_bytes(), false)?;
    }
    measure("increased-by", &mut || {
        Ok(json!(scan.next(
            ScanQuery {
                mode: ScanMode::IncreasedBy,
                ..ScanQuery::exact("1")
            },
            &cancel
        )?))
    })?;
    drop(scan);
    for offset in (0..length).step_by(65536) {
        write_exact(&*memory, base + offset, &100_f32.to_le_bytes(), false)?;
    }
    let mut float_scan = ScanSession::new(memory.clone(), ValueType::F32, options);
    measure("rounded", &mut || {
        Ok(json!(float_scan.first(
            ScanQuery {
                rounding: FloatMatchMode::Rounded,
                ..ScanQuery::exact("100.00")
            },
            &cancel
        )?))
    })?;
    drop(float_scan);
    let first_slot = base.next_multiple_of(65536);
    let target = base + 32;
    let mut expected = 0;
    for slot in (first_slot..base + length).step_by(65536) {
        write_exact(&*memory, slot, &target.to_le_bytes(), false)?;
        expected += 1;
    }
    let request = PointerMapRequest {
        output: temp.path().join("source.cerptrmap"),
        options: ScanOptions {
            start: base,
            end: base + length,
            alignment: Some(4096),
            workers,
            ..Default::default()
        },
    };
    let mut map = None;
    measure("pointer-map", &mut || {
        let m = PointerMap::capture(&*memory, &request, &cancel, &PointerProgress::default())?;
        let info = json!(m.info);
        map = Some(m);
        Ok(info)
    })?;
    let map = map.unwrap();
    let mut request = PointerScanRequest {
        output: temp.path().join("paths.cerptr"),
        target,
        max_depth: 1,
        max_offset: 0,
        alignment: Some(4096),
        ..Default::default()
    };
    let mut found = None;
    measure("pointer-scan", &mut || {
        let result = scan_pointers(&map, &request, &cancel, &PointerProgress::default())?;
        if result.info.report.records != expected {
            return Err(invalid("benchmark pointer count mismatch"));
        }
        let info = json!(result.info.report);
        found = Some(result);
        Ok(info)
    })?;
    let found = found.unwrap();
    request.output = temp.path().join("rescan.cerptr");
    measure("pointer-rescan", &mut || {
        let result = rescan_pointers(&found, &map, &request, &cancel, &PointerProgress::default())?;
        if result.info.report.matched != expected {
            return Err(invalid("benchmark rescan count mismatch"));
        }
        Ok(json!(result.info.report))
    })?;
    let context = ScriptContext::new(memory.clone());
    let mut xml = String::from("<CheatTable><CheatEntries>");
    for id in 1..=10000 {
        xml.push_str(&format!("<CheatEntry><ID>{id}</ID><Description>Item</Description><VariableType>4 Bytes</VariableType><Address>{:X}</Address></CheatEntry>",base+((id as u64*4)%length)));
    }
    xml.push_str("</CheatEntries></CheatTable>");
    *context.table.lock().map_err(|_| invalid("table lock"))? = CheatTable::parse(&xml)?;
    let request = TableBatchRequest {
        operation: TableBatchOperation::Read,
        ..Default::default()
    };
    measure("ct-batch-read", &mut || {
        let report = execute_table_batch(&context, &request, |_, _| unreachable!())?;
        if report.items.iter().any(|i| i.status != "success") {
            return Err(invalid("benchmark batch failure"));
        }
        Ok(
            json!({"records":report.items.len(),"physical_read_bytes":report.items.iter().map(|i|i.transferred).sum::<usize>()}),
        )
    })?;
    let request = TableBatchRequest {
        operation: TableBatchOperation::Write,
        values: (1..=10000).map(|id| (id, "42".into())).collect(),
        ..Default::default()
    };
    measure("ct-batch-write", &mut || {
        let report = execute_table_batch(&context, &request, |_, _| unreachable!())?;
        if report.items.iter().any(|i| i.status != "success") {
            return Err(invalid("benchmark batch failure"));
        }
        Ok(
            json!({"records":report.items.len(),"physical_write_bytes":report.items.iter().map(|i|i.transferred).sum::<usize>()}),
        )
    })?;
    let mut lua = ce_lua::LuaRuntime::new(context)?;
    measure("lua-api", &mut || {
        lua.execute(
            &format!("for i=1,100000 do assert(readInteger({base})~=nil) end"),
            "benchmark",
        )?;
        Ok(json!({"lua_version":ce_lua::LUA_VERSION,"calls":100000,"physical_read_bytes":400000}))
    })?;
    Ok(
        json!({"scenario":"phase3","size_mib":size,"workers":workers,"pointer_alignment":4096,"pointer_seed_stride":65536,"expected_paths":expected,"seed":"5eedcafef00d1234","stages":rows}),
    )
}
fn disk_bytes(path: &Path) -> u64 {
    std::fs::read_dir(path)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| {
            let path = entry.path();
            if path.is_dir() {
                disk_bytes(&path)
            } else {
                entry.metadata().map_or(0, |m| m.len())
            }
        })
        .sum()
}
fn snapshot_worker(
    size: usize,
    scenario: &str,
    workers: usize,
    memory: Arc<ProcessSession>,
    base: u64,
    length: u64,
) -> Result<Value> {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    let (mode, sampling) = scenario
        .rsplit_once('-')
        .ok_or_else(|| invalid("snapshot benchmark scenario requires mode-strategy"))?;
    let mode: SnapshotMode = mode.parse()?;
    let sampling: SamplingMode = sampling.parse()?;
    // Identical sparse seeds across target sizes and runs, outside measured capture.
    for offset in (0..length).step_by(64 * 1024) {
        write_exact(&*memory, base + offset, &123456_u32.to_le_bytes(), false)?;
    }
    let context = ScriptContext::new(memory);
    let temp = tempfile::tempdir_in(std::env::current_dir()?.join("target"))?;
    let output = temp.path().join("capture.cersnap");
    let options = ScanOptions {
        start: base,
        end: base + length,
        ..Default::default()
    };
    let source = if mode == SnapshotMode::MemoryRegions {
        SnapshotSource::Regions { options }
    } else {
        SnapshotSource::Scan {
            value_type: ValueType::U32,
            query: ScanQuery::exact("123456"),
            options,
        }
    };
    let mut request = SnapshotRequest::new(output.clone(), mode, source);
    request.sampling = sampling;
    request.workers = workers;
    if mode == SnapshotMode::CandidateWindows {
        request.before = Some(0);
        request.after = Some(60);
    }
    let stop = Arc::new(AtomicBool::new(false));
    let peak = Arc::new(AtomicU64::new(0));
    let monitor = {
        let stop = stop.clone();
        let peak = peak.clone();
        let root = output.clone();
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                peak.fetch_max(disk_bytes(&root), Ordering::Relaxed);
                std::thread::sleep(Duration::from_millis(10));
            }
        })
    };
    let before = ce_core::windows::resource_usage();
    let started = Instant::now();
    let result = capture_snapshot(&context, &request, None, &SnapshotProgress::default());
    let capture_seconds = started.elapsed().as_secs_f64();
    let after_capture = ce_core::windows::resource_usage();
    stop.store(true, Ordering::Relaxed);
    monitor
        .join()
        .map_err(|_| invalid("disk monitor panicked"))?;
    let report = result?;
    let final_disk_bytes = disk_bytes(&output);
    let peak_disk_bytes = peak.load(Ordering::Relaxed).max(final_disk_bytes);
    let reader = SnapshotReader::open(&output)?;
    let started = Instant::now();
    reader.verify()?;
    let verify_seconds = started.elapsed().as_secs_f64();
    let export_file = temp.path().join("export.jsonl");
    let mut writer = std::io::BufWriter::new(File::create(&export_file)?);
    let export_before = ce_core::windows::resource_usage();
    let started = Instant::now();
    reader.export(0, "jsonl", &mut writer, &context.cancel)?;
    writer.flush()?;
    writer.get_ref().sync_all()?;
    let export_seconds = started.elapsed().as_secs_f64();
    let after = ce_core::windows::resource_usage();
    Ok(
        json!({"scenario":format!("snapshot-{scenario}"),"size_mib":size,"workers":workers,"memory_budget":request.memory_budget,"chunk_size":request.chunk_size,"capture_seconds":capture_seconds,"verify_seconds":verify_seconds,"export_seconds":export_seconds,"capture_cpu_seconds":after_capture.cpu_seconds-before.cpu_seconds,"export_cpu_seconds":after.cpu_seconds-export_before.cpu_seconds,"peak_working_set":after.peak_working_set,"final_disk_bytes":final_disk_bytes,"peak_disk_bytes":peak_disk_bytes,"peak_temporary_excess_bytes":peak_disk_bytes.saturating_sub(final_disk_bytes),"export_disk_bytes":std::fs::metadata(export_file)?.len(),"report":report}),
    )
}
pub fn run(sizes: &str, repeats: usize, output: &Path) -> Result<Value> {
    if cfg!(debug_assertions) {
        return Err(invalid("benchmark requires a Release build"));
    }
    if repeats == 0 {
        return Err(invalid("repeats must be positive"));
    }
    let sizes = sizes
        .split(',')
        .map(|s| s.parse::<usize>().map_err(|_| invalid("invalid size list")))
        .collect::<Result<Vec<_>>>()?;
    let exe = std::env::current_exe()?;
    let mut results = Vec::new();
    for size in sizes {
        for scenario in ["exact", "unknown", "changed", "dense"] {
            for repeat in 0..repeats {
                eprintln!(
                    "Benchmark: {size} MiB {scenario}, repetition {} of {repeats}",
                    repeat + 1
                );
                let output = Command::new(&exe)
                    .args([
                        "--json",
                        "bench-worker",
                        "--size",
                        &size.to_string(),
                        "--scenario",
                        scenario,
                        "--workers",
                        "4",
                    ])
                    .output()?;
                if !output.status.success() {
                    return Err(Error::Script(
                        String::from_utf8_lossy(&output.stderr).into(),
                    ));
                }
                let mut record: Value =
                    serde_json::from_slice(&output.stdout).map_err(|e| invalid(e.to_string()))?;
                record["repeat"] = json!(repeat + 1);
                results.push(record);
            }
        }
    }
    for scenario in ["native-inproc", "native-isolated"] {
        for repeat in 0..repeats {
            eprintln!(
                "Benchmark: {scenario}, repetition {} of {repeats}",
                repeat + 1
            );
            let output = Command::new(&exe)
                .args([
                    "--json",
                    "bench-worker",
                    "--size",
                    "64",
                    "--scenario",
                    scenario,
                    "--workers",
                    "4",
                ])
                .output()?;
            if !output.status.success() {
                return Err(Error::Script(
                    String::from_utf8_lossy(&output.stderr).into(),
                ));
            }
            let mut record: Value =
                serde_json::from_slice(&output.stdout).map_err(|e| invalid(e.to_string()))?;
            record["repeat"] = json!(repeat + 1);
            results.push(record);
        }
    }
    let rustc = Command::new("rustc")
        .arg("--version")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    let git_text = |args: &[&str]| {
        Command::new("git")
            .args(args)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
    };
    let report = json!({"schema_version":1,"seed":"5eedcafef00d1234","repeats":repeats,"rustc":rustc,"source_revision":git_text(&["rev-parse","HEAD"]),"source_dirty":git_text(&["status","--porcelain"]).map(|s|!s.is_empty()),"unix_timestamp":std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0,|d|d.as_secs()),"processor":std::env::var("PROCESSOR_IDENTIFIER").ok(),"host":std::env::var("COMPUTERNAME").ok(),"os":std::env::consts::OS,"architecture":std::env::consts::ARCH,"logical_cpus":std::thread::available_parallelism().map_or(1,|n|n.get()),"profile":"release","notes":"Each sample runs in a fresh scanner process. Target allocation and rescan preparation are excluded from scan CPU/time. Peak working set includes rescan preparation; OS file cache is outside the scanner buffer budget.","results":results});
    if let Some(parent) = output.parent() {
        std::fs::create_dir_all(parent)?;
    }
    serde_json::to_writer_pretty(File::create(output)?, &report)
        .map_err(|e| invalid(e.to_string()))?;
    let csv_path = output.with_extension("csv");
    let mut csv = File::create(&csv_path)?;
    writeln!(
        csv,
        "scenario,size_mib,repeat,workers,elapsed_seconds,throughput_mib_s,cpu_seconds,peak_working_set,private_bytes,snapshot_bytes,peak_snapshot_bytes,matches,startup_seconds,compilation_seconds,cache_hit,host_cpu_seconds,host_peak_working_set,host_private_bytes"
    )?;
    for row in report["results"].as_array().expect("results array") {
        let fields = [
            row["scenario"].as_str().unwrap_or("").to_string(),
            row["size_mib"].to_string(),
            row["repeat"].to_string(),
            row["workers"].to_string(),
            row["stats"]["elapsed_seconds"]
                .as_f64()
                .or_else(|| row["elapsed_seconds"].as_f64())
                .unwrap_or(0.0)
                .to_string(),
            row["throughput_mib_s"].to_string(),
            row["cpu_seconds"].to_string(),
            row["peak_working_set"].to_string(),
            row["private_bytes"].to_string(),
            row["stats"]["snapshot_bytes"].to_string(),
            row["stats"]["peak_snapshot_bytes"].to_string(),
            row["stats"]["matches"].to_string(),
            row["startup_seconds"].to_string(),
            row["compilation"]["elapsed_seconds"].to_string(),
            row["compilation"]["cache_hit"].to_string(),
            row["host"]["resources"]["cpu_seconds"].to_string(),
            row["host"]["resources"]["peak_working_set"].to_string(),
            row["host"]["resources"]["private_bytes"].to_string(),
        ];
        writeln!(csv, "{}", fields.join(","))?;
    }
    let calls_path = output.with_extension("calls.csv");
    let mut csv = File::create(&calls_path)?;
    writeln!(
        csv,
        "scenario,repeat,batch,calls,reads,seconds,seconds_per_call,seconds_per_read"
    )?;
    for row in report["results"].as_array().expect("results array") {
        if let Some(calls) = row["calls"].as_array() {
            for call in calls {
                let seconds = call["seconds"].as_f64().unwrap_or(0.0);
                writeln!(
                    csv,
                    "{},{},{},{},{},{},{},{}",
                    row["scenario"].as_str().unwrap_or(""),
                    row["repeat"],
                    call["batch"],
                    call["calls"],
                    call["reads"],
                    seconds,
                    seconds / call["calls"].as_f64().unwrap_or(1.0),
                    seconds / call["reads"].as_f64().unwrap_or(1.0)
                )?;
            }
        }
    }
    Ok(
        json!({"json":output,"csv":csv_path,"calls_csv":calls_path,"samples":report["results"].as_array().expect("results array").len()}),
    )
}
