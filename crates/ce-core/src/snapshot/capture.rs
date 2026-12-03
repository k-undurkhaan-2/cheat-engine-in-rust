use super::{SnapshotReader, format::*, sort};
use crate::*;
use std::{
    fs::{File, OpenOptions},
    io::{BufReader, BufWriter, Seek, Write},
    path::Path,
    sync::{
        Arc, RwLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

struct Counted {
    inner: Arc<dyn MemoryAccess>,
    attempts: AtomicU64,
    transferred: AtomicU64,
}
impl MemoryAccess for Counted {
    fn pid(&self) -> u32 {
        self.inner.pid()
    }
    fn pointer_width(&self) -> usize {
        self.inner.pointer_width()
    }
    fn creation_time(&self) -> Result<u64> {
        self.inner.creation_time()
    }
    fn is_alive(&self) -> bool {
        self.inner.is_alive()
    }
    fn query_region(&self, address: u64) -> Result<MemoryRegion> {
        self.inner.query_region(address)
    }
    fn regions(&self) -> Result<Vec<MemoryRegion>> {
        self.inner.regions()
    }
    fn modules(&self) -> Result<Vec<ModuleInfo>> {
        self.inner.modules()
    }
    fn read_into(&self, a: u64, b: &mut [u8]) -> Result<usize> {
        self.attempts.fetch_add(b.len() as u64, Ordering::Relaxed);
        let result = self.inner.read_into(a, b);
        let n = match &result {
            Ok(n) => *n,
            Err(Error::Memory { transferred, .. }) => *transferred,
            _ => 0,
        };
        self.transferred.fetch_add(n as u64, Ordering::Relaxed);
        result
    }
    fn write(&self, _: u64, _: &[u8]) -> Result<usize> {
        Err(Error::Unsupported("capture is read-only".into()))
    }
}

pub fn capture_snapshot(
    context: &ScriptContext,
    request: &SnapshotRequest,
    seed: Option<ScanView>,
    progress: &SnapshotProgress,
) -> Result<SnapshotReport> {
    request.validate()?;
    context.check()?;
    let identity = SnapshotIdentity {
        pid: context.memory.pid(),
        creation_time: context.memory.creation_time()?,
        pointer_width: context.memory.pointer_width(),
    };
    // Freeze source definitions, not the target's memory or pointer resolutions.
    let mut ctx = context.clone();
    ctx.symbols = Arc::new(RwLock::new(
        context
            .symbols
            .read()
            .map_err(|_| invalid("symbol lock"))?
            .clone(),
    ));
    ctx.table = Arc::new(std::sync::Mutex::new(
        context
            .table
            .lock()
            .map_err(|_| invalid("table lock"))?
            .clone(),
    ));
    let memory = Arc::new(Counted {
        inner: context.memory.clone(),
        attempts: AtomicU64::new(0),
        transferred: AtomicU64::new(0),
    });
    ctx.memory = memory.clone();
    std::fs::create_dir_all(&request.output)?;
    let root = request.output.canonicalize()?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join(".writer.lock"))?;
    lock.try_lock()
        .map_err(|e| invalid(format!("snapshot series is already being written: {e}")))?;
    let manifest_path = root.join("manifest.json");
    let mut manifest = if manifest_path.exists() {
        if !request.append {
            return Err(invalid("snapshot exists; use append"));
        }
        let reader = SnapshotReader::open(&root)?;
        reader.verify_with_cancel(&context.cancel)?;
        let m = reader.manifest;
        if m.version == 1 && request.requires_v2() {
            return Err(invalid("new scan semantics require a V2 snapshot series"));
        }
        if m.identity != identity || m.request.definition()? != request.definition()? {
            return Err(invalid(
                "append process identity or capture definition mismatch",
            ));
        }
        m
    } else {
        if request.append {
            return Err(invalid("cannot append to a missing series"));
        }
        SnapshotManifest {
            version: SNAPSHOT_VERSION,
            tool_version: env!("CARGO_PKG_VERSION").into(),
            identity,
            request: request.clone(),
            frames: Vec::new(),
        }
    };
    if matches!(request.source, SnapshotSource::CurrentScan) && manifest.frames.is_empty() {
        let v = seed
            .as_ref()
            .ok_or_else(|| invalid("current-scan requires a completed scan"))?;
        if v.metadata().pid != manifest.identity.pid
            || v.metadata().pointer_width != manifest.identity.pointer_width
            || v.metadata()
                .creation_time
                .is_some_and(|t| t != manifest.identity.creation_time)
        {
            return Err(invalid("scan seed belongs to a different target process"));
        }
        if request.mode == SnapshotMode::ExactPool && v.metadata().query.mode != ScanMode::Exact {
            return Err(invalid("exact-pool requires an exact scan generation"));
        }
        if v.metadata().width > request.chunk_size
            || v.metadata().options.chunk_size > request.memory_budget / 4
        {
            return Err(invalid("scan generation exceeds capture buffer budget"));
        }
    }
    let initial = manifest.frames.len();
    let started = Instant::now();
    let origin = unix_micros();
    let mut complete = true;
    let mut last = SnapshotStats::default();
    for ordinal in 0..request.frames {
        let due = Duration::from_millis(
            ordinal
                .checked_mul(request.interval_ms)
                .ok_or_else(|| invalid("schedule overflow"))?,
        );
        while started.elapsed() < due {
            ctx.check()?;
            std::thread::sleep(
                due.saturating_sub(started.elapsed())
                    .min(Duration::from_millis(20)),
            );
        }
        ctx.check()?;
        memory.attempts.store(0, Ordering::Relaxed);
        memory.transferred.store(0, Ordering::Relaxed);
        let temporary = tempfile::Builder::new()
            .prefix(".pending-")
            .tempdir_in(&root)?;
        let stage = temporary.path();
        let frame_started = unix_micros();
        let mut frame = SnapshotFrame {
            version: manifest.version,
            index: manifest.frames.len() as u64,
            mode: request.mode,
            sampling: request.sampling,
            scheduled_us: origin.saturating_add(due.as_micros() as u64),
            started_us: frame_started,
            finished_us: 0,
            overrun_us: 0,
            interval_ms: request.interval_ms,
            workers: request.workers,
            memory_budget: request.memory_budget,
            chunk_size: request.chunk_size,
            stats: SnapshotStats {
                discovery_complete: true,
                capture_complete: true,
                ..Default::default()
            },
            scan: None,
            source_sha256: None,
            modules: ctx
                .memory
                .modules()?
                .into_iter()
                .map(|m| SnapshotModule {
                    name: m.name,
                    base: m.base,
                    size: m.size,
                })
                .collect(),
            regions: Vec::new(),
            region_query: None,
            skipped: Vec::new(),
            files: Vec::new(),
        };
        let selection_dir =
            if request.sampling == SamplingMode::Fixed && !manifest.frames.is_empty() {
                let first_dir = child(&root, &manifest.frames[0].directory)?;
                let first: SnapshotFrame = read_json(&child(&first_dir, "frame.json")?)?;
                frame.scan = first.scan;
                frame.source_sha256 = first.source_sha256;
                frame.skipped = first.skipped;
                frame.regions = first.regions;
                frame.stats.discovery_complete = first.stats.discovery_complete;
                first_dir
            } else {
                let t = Instant::now();
                discover(&ctx, request, seed.as_ref(), stage, &mut frame)?;
                frame.stats.discovery_seconds = t.elapsed().as_secs_f64();
                stage.to_path_buf()
            };
        let sampled = Instant::now();
        if request.mode == SnapshotMode::ExactPool {
            capture_pool(&ctx, request, stage, &selection_dir, &mut frame, progress)?;
            if request.sampling == SamplingMode::Rediscover {
                for name in ["selection.bin", "discovery.bin", "sources.jsonl"] {
                    let p = stage.join(name);
                    if p.exists() {
                        std::fs::remove_file(p)?;
                    }
                }
            }
        } else {
            if frame.version >= 3 {
                capture_region_metadata(&ctx, &selection_dir, &mut frame)?;
            }
            capture_ranges(&ctx, request, stage, &selection_dir, &mut frame, progress)?;
            if request.mode == SnapshotMode::CandidateWindows {
                let mut records = 0;
                let mut valid_records = 0;
                super::reader::visit_directory(
                    stage,
                    &selection_dir,
                    &frame,
                    &ctx.cancel,
                    |sample| {
                        records += 1;
                        if sample.value.is_some() {
                            valid_records += 1;
                        }
                        Ok(())
                    },
                )?;
                frame.stats.records = records;
                frame.stats.valid_records = valid_records;
            }
            progress
                .records
                .fetch_add(frame.stats.records, Ordering::Relaxed);
        }
        frame.stats.sample_seconds = sampled.elapsed().as_secs_f64();
        frame.stats.read_attempt_bytes = memory.attempts.load(Ordering::Relaxed);
        frame.stats.read_transferred_bytes = memory.transferred.load(Ordering::Relaxed);
        ctx.check()?;
        let publishing = Instant::now();
        for entry in std::fs::read_dir(stage)? {
            let p = entry?.path();
            if p.is_file() {
                OpenOptions::new().write(true).open(&p)?.sync_all()?;
                frame.files.push(digest_with_cancel(&p, &ctx.cancel)?);
            }
        }
        frame.files.sort_by(|a, b| a.name.cmp(&b.name));
        frame.stats.file_bytes = frame.files.iter().map(|f| f.bytes).sum();
        frame.stats.publish_seconds = publishing.elapsed().as_secs_f64();
        frame.finished_us = unix_micros();
        frame.overrun_us = if request.interval_ms == 0 {
            0
        } else {
            frame.finished_us.saturating_sub(
                frame
                    .scheduled_us
                    .saturating_add(request.interval_ms.saturating_mul(1000)),
            )
        };
        if frame.version < 3 {
            frame.region_query = None;
            frame.stats.region_metadata_complete = None;
            for region in &mut frame.regions {
                region.win32 = None;
                if frame.version == 1 {
                    region.copy_on_write = None;
                }
            }
        }
        write_json(&stage.join("frame.json"), &frame)?;
        let frame_hash = digest(&stage.join("frame.json"))?.sha256;
        ctx.check()?;
        let name = format!(
            "frame-{:08}-{}",
            frame.index,
            stage
                .file_name()
                .unwrap()
                .to_string_lossy()
                .trim_start_matches('.')
        );
        let destination = root.join(&name);
        std::fs::rename(stage, &destination)?;
        manifest.frames.push(SnapshotFrameRef {
            directory: name,
            sha256: frame_hash,
        });
        // A failed manifest replacement leaves an unreferenced immutable directory.
        write_json(&manifest_path, &manifest)?;
        complete &= frame.stats.discovery_complete
            && frame.stats.capture_complete
            && frame.stats.region_metadata_complete != Some(false);
        last = frame.stats;
        progress.frames.fetch_add(1, Ordering::Relaxed);
    }
    Ok(SnapshotReport {
        output: root,
        frames_written: (manifest.frames.len() - initial) as u64,
        total_frames: manifest.frames.len() as u64,
        complete,
        last,
    })
}

fn capture_region_metadata(
    ctx: &ScriptContext,
    selection_dir: &Path,
    frame: &mut SnapshotFrame,
) -> Result<()> {
    let mut input = BufReader::new(File::open(selection_dir.join("selection.bin"))?);
    let mut unresolved = false;
    let ranges = std::iter::from_fn(|| {
        loop {
            if let Err(error) = ctx.cancel.check() {
                return Some(Err(error));
            }
            match Selection::read(&mut input) {
                Ok(Some(row)) if row.address == NONE => unresolved = true,
                Ok(Some(row)) => {
                    return Some(
                        row.start
                            .checked_add(row.length)
                            .map(|end| RegionRange {
                                start: row.start,
                                end,
                            })
                            .ok_or_else(|| invalid("selection range overflow")),
                    );
                }
                Ok(None) => return None,
                Err(error) => return Some(Err(error)),
            }
        }
    });
    let observed = query_regions_sorted(ctx.memory.as_ref(), ranges, &ctx.cancel)?;
    frame.regions = observed.regions.into_iter().map(Into::into).collect();
    frame.region_query = Some(observed.query);
    frame.stats.region_metadata_complete = Some(observed.complete && !unresolved);
    Ok(())
}

fn selection(
    address: u64,
    ty: ValueType,
    width: usize,
    source: u64,
    request: &SnapshotRequest,
    memory: &dyn MemoryAccess,
) -> Result<Selection> {
    if width == 0 || width > request.chunk_size {
        return Err(invalid("value width must fit the configured capture chunk"));
    }
    if address == NONE {
        return Ok(Selection {
            address,
            ty: type_code(ty),
            width: width as u64,
            source,
            start: NONE,
            length: 0,
        });
    }
    let start = address
        .checked_sub(request.before.unwrap_or(0))
        .ok_or_else(|| invalid("window address underflow"))?;
    let end = address
        .checked_add(width as u64)
        .and_then(|a| a.checked_add(request.after.unwrap_or(0)))
        .ok_or_else(|| invalid("window address overflow"))?;
    if memory.pointer_width() == 4 && end > 1_u64 << 32 {
        return Err(invalid("window exceeds x86 address space"));
    }
    Ok(Selection {
        address,
        ty: type_code(ty),
        width: width as u64,
        source,
        start,
        length: end - start,
    })
}
fn discover(
    ctx: &ScriptContext,
    r: &SnapshotRequest,
    seed: Option<&ScanView>,
    stage: &Path,
    frame: &mut SnapshotFrame,
) -> Result<()> {
    let unsorted = stage.join("unsorted.bin");
    let mut index = BufWriter::new(File::create(&unsorted)?);
    let mut sources = BufWriter::new(File::create(stage.join("sources.jsonl"))?);
    match &r.source {
        SnapshotSource::CurrentScan | SnapshotSource::Scan { .. } => {
            let view = if let SnapshotSource::Scan {
                value_type,
                query,
                options,
            } = &r.source
            {
                let mut options = options.clone();
                options.workers = r.workers;
                options.memory_budget = r.memory_budget / 2;
                options.chunk_size = r.chunk_size;
                options.snapshot_root = stage.join("scan-work");
                let mut scan = ScanSession::new(ctx.memory.clone(), *value_type, options);
                scan.first(query.clone(), &ctx.cancel)?;
                scan.view()?
            } else {
                seed.cloned().ok_or_else(|| invalid("no scan generation"))?
            };
            let meta = view.metadata();
            frame.scan = Some(meta.clone());
            frame.stats.discovery_complete = view.stats().complete;
            let mut reads = BufWriter::new(File::create(stage.join("scan-blocks.jsonl"))?);
            for block in view.read_blocks() {
                ctx.check()?;
                serde_json::to_writer(&mut reads, &block).map_err(json_error)?;
                reads.write_all(b"\n")?;
            }
            reads.flush()?;
            let mut values = BufWriter::new(File::create(stage.join("discovery.bin"))?);
            view.visit(&ctx.cancel, |address, bytes| {
                selection(address, meta.value_type, meta.width, NONE, r, &*ctx.memory)?
                    .write(&mut index)?;
                values.write_all(&address.to_le_bytes())?;
                values.write_all(bytes)?;
                Ok(())
            })?;
            values.flush()?;
            drop(view);
            // ScanSession owns its temporary children; remove the now-empty work root.
            let scan_work = stage.join("scan-work");
            if scan_work.exists() {
                std::fs::remove_dir(scan_work)?;
            }
        }
        SnapshotSource::Table { ids } => {
            let records = ctx
                .table
                .lock()
                .map_err(|_| invalid("table lock"))?
                .records()?;
            let mut selected: std::collections::BTreeSet<u32> = ids.iter().copied().collect();
            for id in ids {
                if !records.iter().any(|x| x.id == *id) {
                    return Err(invalid(format!("CT entry {id} not found")));
                }
            }
            loop {
                let old = selected.len();
                for record in &records {
                    if record.parent.is_some_and(|p| selected.contains(&p)) {
                        selected.insert(record.id);
                    }
                }
                if old == selected.len() {
                    break;
                }
            }
            for record in records {
                ctx.check()?;
                if !ids.is_empty() && !selected.contains(&record.id) {
                    continue;
                }
                if record.group {
                    continue;
                }
                let Some(ty) = record
                    .value_type
                    .filter(|_| record.unsupported.is_none() && record.script.is_none())
                else {
                    frame
                        .skipped
                        .push(format!("CT {}: unsupported or script entry", record.id));
                    continue;
                };
                source_selection(
                    ctx,
                    r,
                    &mut index,
                    &mut sources,
                    frame,
                    record.address,
                    ty,
                    ty.width().unwrap_or(record.length),
                    format!("ct:{:010}", record.id),
                    Some(record.description),
                )?;
            }
        }
        SnapshotSource::Addresses { path } => {
            // Freeze file bytes for this discovery pass, including the recorded hash.
            let copy = stage.join("source-input.jsonl");
            std::fs::copy(path, &copy)?;
            frame.source_sha256 = Some(digest(&copy)?.sha256);
            let mut reader = BufReader::new(File::open(&copy)?);
            let mut ordinal = 0_u64;
            while let Some(text) = sort::line(&mut reader)? {
                ctx.check()?;
                if text.trim().is_empty() {
                    continue;
                }
                let row: SnapshotAddress = serde_json::from_str(&text).map_err(json_error)?;
                let width = row
                    .value_type
                    .width()
                    .or(row.length)
                    .ok_or_else(|| invalid("variable-width address needs length"))?;
                let key = row
                    .id
                    .map(|id| format!("file:{id}"))
                    .unwrap_or_else(|| format!("row:{ordinal:016X}"));
                ordinal += 1;
                source_selection(
                    ctx,
                    r,
                    &mut index,
                    &mut sources,
                    frame,
                    AddressExpr::new(row.address),
                    row.value_type,
                    width,
                    key,
                    row.label,
                )?;
            }
        }
        SnapshotSource::Regions { options } => {
            let mut low = options.start;
            let mut high = options.end;
            if let Some(name) = &options.module {
                let m = ctx
                    .memory
                    .modules()?
                    .into_iter()
                    .find(|m| m.name.eq_ignore_ascii_case(name))
                    .ok_or_else(|| invalid("module not found"))?;
                low = low.max(m.base);
                high = high.min(m.base.saturating_add(m.size));
            }
            for region in ctx.memory.regions()? {
                if !region.readable
                    || options.writable.is_some_and(|x| x != region.writable)
                    || options.executable.is_some_and(|x| x != region.executable)
                    || options
                        .copy_on_write
                        .is_some_and(|x| region.copy_on_write != Some(x))
                    || options.kind.is_some_and(|x| x != region.kind)
                {
                    continue;
                }
                let start = low.max(region.base);
                let end = high.min(region.base.saturating_add(region.size));
                if start >= end {
                    continue;
                }
                frame.regions.push(region.into());
                Selection {
                    address: start,
                    ty: 12,
                    width: 0,
                    source: NONE,
                    start,
                    length: end - start,
                }
                .write(&mut index)?;
            }
        }
    }
    index.flush()?;
    sources.flush()?;
    drop(index);
    drop(sources);
    sort::sort_selection(
        &unsorted,
        &stage.join("selection.bin"),
        r.memory_budget / 4,
        &ctx.cancel,
    )?;
    std::fs::remove_file(unsorted)?;
    Ok(())
}
#[allow(clippy::too_many_arguments)]
fn source_selection(
    ctx: &ScriptContext,
    r: &SnapshotRequest,
    index: &mut BufWriter<File>,
    sources: &mut BufWriter<File>,
    frame: &mut SnapshotFrame,
    expression: AddressExpr,
    ty: ValueType,
    width: usize,
    key: String,
    label: Option<String>,
) -> Result<()> {
    let (address, error) = match expression.resolve(&*ctx.memory, &ctx.symbols) {
        Ok(a) => (a, None),
        Err(Error::ProcessExited) => return Err(Error::ProcessExited),
        Err(e) => {
            frame.stats.discovery_complete = false;
            (NONE, Some(e.to_string()))
        }
    };
    let offset = sources.stream_position()?;
    serde_json::to_writer(
        &mut *sources,
        &SourceRow {
            key,
            expression,
            label,
            error,
        },
    )
    .map_err(json_error)?;
    sources.write_all(b"\n")?;
    selection(address, ty, width, offset, r, &*ctx.memory)?.write(index)
}

fn capture_pool(
    ctx: &ScriptContext,
    r: &SnapshotRequest,
    stage: &Path,
    seed_dir: &Path,
    frame: &mut SnapshotFrame,
    progress: &SnapshotProgress,
) -> Result<()> {
    let meta = frame
        .scan
        .as_ref()
        .ok_or_else(|| invalid("pool requires scan metadata"))?;
    let width = meta.width;
    let predicate = crate::scan::Predicate::new(meta.value_type, &meta.query, true, 0)?;
    let mut output = BufWriter::new(File::create(stage.join("pool.bin"))?);
    let mut reads = BufWriter::new(File::create(stage.join("reads.jsonl"))?);
    if r.sampling == SamplingMode::Rediscover {
        use std::io::Read;
        let mut input = BufReader::new(File::open(seed_dir.join("discovery.bin"))?);
        let mut bytes = vec![0; 8 + width];
        let valid = vec![1; width];
        loop {
            ctx.check()?;
            if input.read(&mut bytes[..1])? == 0 {
                break;
            }
            input.read_exact(&mut bytes[1..])?;
            output.write_all(&bytes)?;
            output.write_all(&bitmap(&valid))?;
            output.write_all(&[2])?;
            frame.stats.records += 1;
            frame.stats.valid_records += 1;
            frame.stats.matching_records += 1;
            frame.stats.requested_bytes += width as u64;
            frame.stats.readable_bytes += width as u64;
            progress.records.fetch_add(1, Ordering::Relaxed);
        }
    } else {
        let mut input = BufReader::new(File::open(seed_dir.join("selection.bin"))?);
        let mut pending = Selection::read(&mut input)?;
        while let Some(first) = pending.take() {
            ctx.check()?;
            let mut batch = vec![first];
            let mut end = first
                .address
                .checked_add(width as u64)
                .ok_or_else(|| invalid("pool address overflow"))?;
            while let Some(row) = Selection::read(&mut input)? {
                if row.address.saturating_sub(end) > 4096
                    || row
                        .address
                        .checked_add(width as u64)
                        .is_none_or(|x| x - first.address > r.chunk_size as u64)
                    || batch.len() >= r.chunk_size / 48
                {
                    pending = Some(row);
                    break;
                }
                end = row.address + width as u64;
                batch.push(row);
            }
            let length = (end - first.address) as usize;
            let mut data = vec![0; length];
            let mut valid = vec![0; length];
            let started_us = unix_micros();
            read_valid(
                &*ctx.memory,
                first.address,
                &mut data,
                &mut valid,
                &ctx.cancel,
            )?;
            serde_json::to_writer(&mut reads, &serde_json::json!({"base":format!("0x{:016X}",first.address),"length":length,"started_us":started_us,"finished_us":unix_micros()})).map_err(json_error)?;
            reads.write_all(b"\n")?;
            for row in batch {
                let offset = (row.address - first.address) as usize;
                let bytes = &data[offset..offset + width];
                let flags = &valid[offset..offset + width];
                let all = flags.iter().all(|v| *v != 0);
                let matched = all && predicate.matches(meta.value_type, bytes, &[]);
                output.write_all(&row.address.to_le_bytes())?;
                output.write_all(bytes)?;
                output.write_all(&bitmap(flags))?;
                output.write_all(&[if !all {
                    0
                } else if matched {
                    2
                } else {
                    1
                }])?;
                frame.stats.records += 1;
                frame.stats.valid_records += u64::from(all);
                frame.stats.matching_records += u64::from(matched);
                frame.stats.requested_bytes += width as u64;
                frame.stats.readable_bytes += flags.iter().map(|b| u64::from(*b != 0)).sum::<u64>();
                progress.records.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
    frame.stats.capture_complete = frame.stats.valid_records == frame.stats.records;
    progress
        .bytes
        .fetch_add(frame.stats.readable_bytes, Ordering::Relaxed);
    output.flush()?;
    reads.flush()?;
    Ok(())
}

fn capture_ranges(
    ctx: &ScriptContext,
    r: &SnapshotRequest,
    stage: &Path,
    seed_dir: &Path,
    frame: &mut SnapshotFrame,
    progress: &SnapshotProgress,
) -> Result<()> {
    let mut input = BufReader::new(File::open(seed_dir.join("selection.bin"))?);
    let mut data = BufWriter::new(File::create(stage.join("data.bin"))?);
    let mut valid = BufWriter::new(File::create(stage.join("valid.bin"))?);
    let mut blocks = BufWriter::new(File::create(stage.join("blocks.jsonl"))?);
    let mut data_offset = 0;
    let mut valid_offset = 0;
    let mut span: Option<(u64, u64)> = None;
    let mut write_span = |start: u64, end: u64| -> Result<()> {
        let mut base = start;
        while base < end {
            ctx.check()?;
            let length = (end - base).min(r.chunk_size as u64) as usize;
            let mut bytes = vec![0; length];
            let mut flags = vec![0; length];
            let started_us = unix_micros();
            let read = read_valid(&*ctx.memory, base, &mut bytes, &mut flags, &ctx.cancel)?;
            let finished_us = unix_micros();
            let mask = bitmap(&flags);
            data.write_all(&bytes)?;
            valid.write_all(&mask)?;
            serde_json::to_writer(
                &mut blocks,
                &SnapshotBlock {
                    base,
                    length: length as u64,
                    data_offset,
                    valid_offset,
                    started_us,
                    finished_us,
                },
            )
            .map_err(json_error)?;
            blocks.write_all(b"\n")?;
            data_offset += length as u64;
            valid_offset += mask.len() as u64;
            frame.stats.requested_bytes += length as u64;
            frame.stats.readable_bytes += read;
            if r.mode == SnapshotMode::MemoryRegions {
                frame.stats.records += 1;
                frame.stats.valid_records += u64::from(read == length as u64);
            }
            progress.bytes.fetch_add(read, Ordering::Relaxed);
            base += length as u64;
        }
        Ok(())
    };
    let mut unresolved = false;
    while let Some(row) = Selection::read(&mut input)? {
        ctx.check()?;
        if row.address == NONE {
            unresolved = true;
            continue;
        }
        let end = row
            .start
            .checked_add(row.length)
            .ok_or_else(|| invalid("selection range overflow"))?;
        match span {
            Some((start, high)) if row.start <= high => span = Some((start, high.max(end))),
            Some((start, high)) => {
                write_span(start, high)?;
                span = Some((row.start, end));
            }
            None => span = Some((row.start, end)),
        }
    }
    if let Some((start, end)) = span {
        write_span(start, end)?;
    }
    frame.stats.capture_complete =
        !unresolved && frame.stats.requested_bytes == frame.stats.readable_bytes;
    data.flush()?;
    valid.flush()?;
    blocks.flush()?;
    Ok(())
}
