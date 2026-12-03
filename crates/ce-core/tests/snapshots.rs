use ce_core::*;

#[test]
fn legacy_series_remain_readable_and_appendable_without_new_semantics() {
    for version in [1, 2] {
        use sha2::{Digest, Sha256};
        let temp = tempfile::tempdir().unwrap();
        let memory = Memory::new(8);
        let ctx = ScriptContext::new(memory);
        let mut request = SnapshotRequest::new(
            temp.path().join("legacy.cersnap"),
            SnapshotMode::MemoryRegions,
            SnapshotSource::Regions {
                options: ScanOptions {
                    start: 0x1000,
                    end: 0x3000,
                    ..Default::default()
                },
            },
        );
        capture_snapshot(&ctx, &request, None, &SnapshotProgress::default()).unwrap();
        let manifest_path = request.output.join("manifest.json");
        let mut manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
        let frame_path = request
            .output
            .join(manifest["frames"][0]["directory"].as_str().unwrap())
            .join("frame.json");
        let mut frame: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&frame_path).unwrap()).unwrap();
        manifest["version"] = version.into();
        frame["version"] = version.into();
        frame.as_object_mut().unwrap().remove("region_query");
        frame["stats"]
            .as_object_mut()
            .unwrap()
            .remove("region_metadata_complete");
        for region in frame["regions"].as_array_mut().unwrap() {
            region.as_object_mut().unwrap().remove("win32");
            if version == 1 {
                region.as_object_mut().unwrap().remove("copy_on_write");
            }
        }
        let bytes = serde_json::to_vec_pretty(&frame).unwrap();
        manifest["frames"][0]["sha256"] = format!("{:x}", Sha256::digest(&bytes)).into();
        std::fs::write(frame_path, bytes).unwrap();
        std::fs::write(
            &manifest_path,
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();
        let legacy = SnapshotReader::open(&request.output).unwrap();
        legacy.verify().unwrap();
        assert!(
            legacy
                .frame(0)
                .unwrap()
                .regions
                .iter()
                .all(|r| r.win32.is_none() && (version != 1 || r.copy_on_write.is_none()))
        );
        request.append = true;
        capture_snapshot(&ctx, &request, None, &SnapshotProgress::default()).unwrap();
        let appended = SnapshotReader::open(&request.output).unwrap();
        appended.verify().unwrap();
        assert_eq!(appended.frame(1).unwrap().version, version);
        assert!(appended.frame(1).unwrap().region_query.is_none());
        assert!(
            appended
                .frame(1)
                .unwrap()
                .stats
                .region_metadata_complete
                .is_none()
        );
        assert_eq!(
            appended
                .window_regions(1, 0x1000, 4)
                .unwrap()
                .region_metadata_complete,
            None
        );
        if let SnapshotSource::Regions { options } = &mut request.source {
            options.copy_on_write = Some(false);
        }
        assert!(capture_snapshot(&ctx, &request, None, &SnapshotProgress::default()).is_err());
        assert_eq!(
            SnapshotReader::open(&request.output)
                .unwrap()
                .manifest
                .frames
                .len(),
            2
        );
    }
}

use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering},
    },
};

struct Memory {
    data: Mutex<Vec<u8>>,
    width: usize,
    identity: AtomicU64,
    alive: AtomicBool,
    hole: AtomicBool,
    reads: AtomicUsize,
    change_after_read: AtomicBool,
    cancel: Mutex<Option<Cancellation>>,
    region_size: AtomicUsize,
    region_protect: AtomicU32,
    region_state: AtomicU32,
    query_fail_at: AtomicU64,
}
impl Memory {
    fn new(width: usize) -> Arc<Self> {
        Self::with_size(width, 8192)
    }
    fn with_size(width: usize, size: usize) -> Arc<Self> {
        let mut data = vec![0; size];
        data[64..68].copy_from_slice(&100_u32.to_le_bytes());
        Arc::new(Self {
            data: Mutex::new(data),
            width,
            identity: AtomicU64::new(42),
            alive: AtomicBool::new(true),
            hole: AtomicBool::new(false),
            reads: AtomicUsize::new(0),
            change_after_read: AtomicBool::new(false),
            cancel: Mutex::new(None),
            region_size: AtomicUsize::new(size),
            region_protect: AtomicU32::new(4),
            region_state: AtomicU32::new(0x1000),
            query_fail_at: AtomicU64::new(u64::MAX),
        })
    }
    fn move_value(&self) {
        let mut d = self.data.lock().unwrap();
        d[64..68].copy_from_slice(&200_u32.to_le_bytes());
        d[4096 + 64..4096 + 68].copy_from_slice(&100_u32.to_le_bytes());
    }
}
impl MemoryAccess for Memory {
    fn creation_time(&self) -> Result<u64> {
        Ok(self.identity.load(Ordering::Relaxed))
    }
    fn pid(&self) -> u32 {
        7
    }
    fn pointer_width(&self) -> usize {
        self.width
    }
    fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Relaxed)
    }
    fn modules(&self) -> Result<Vec<ModuleInfo>> {
        Ok(vec![ModuleInfo {
            name: "fixture.exe".into(),
            base: 0x1000,
            size: self.data.lock().unwrap().len() as u64,
        }])
    }
    fn query_region(&self, address: u64) -> Result<MemoryRegion> {
        if address == self.query_fail_at.load(Ordering::Relaxed) {
            return Err(Error::Memory {
                operation: "query",
                address,
                code: 5,
                transferred: 0,
            });
        }
        let end = 0x1000 + self.region_size.load(Ordering::Relaxed) as u64;
        let (base, size, state) = if address < 0x1000 {
            (0, 0x1000, 0x10000)
        } else if address < end {
            (
                0x1000,
                end - 0x1000,
                self.region_state.load(Ordering::Relaxed),
            )
        } else {
            (end, (1_u64 << 32) - end, 0x10000)
        };
        Ok(MemoryRegion::from_win32(
            base,
            size,
            Win32RegionMetadata {
                state,
                protect: self.region_protect.load(Ordering::Relaxed),
                r#type: 0x20000,
                allocation_base: 0x1000,
                allocation_protect: 4,
                valid_fields: 0,
            },
        ))
    }
    fn regions(&self) -> Result<Vec<MemoryRegion>> {
        Ok(vec![self.query_region(0x1000)?])
    }
    fn read_into(&self, address: u64, buffer: &mut [u8]) -> Result<usize> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        if !self.is_alive() {
            return Err(Error::ProcessExited);
        }
        let offset = address
            .checked_sub(0x1000)
            .ok_or_else(|| invalid("outside fixture"))? as usize;
        if offset + buffer.len() > self.data.lock().unwrap().len() {
            return Err(invalid("outside fixture"));
        }
        let n = if self.hole.load(Ordering::Relaxed) {
            if offset >= 4096 {
                0
            } else {
                buffer.len().min(4096 - offset)
            }
        } else {
            buffer.len()
        };
        buffer[..n].copy_from_slice(&self.data.lock().unwrap()[offset..offset + n]);
        if self.change_after_read.swap(false, Ordering::Relaxed) {
            self.move_value();
        }
        if let Some(c) = self.cancel.lock().unwrap().as_ref() {
            c.cancel();
        }
        if n < buffer.len() {
            Err(Error::Memory {
                operation: "read",
                address,
                code: 299,
                transferred: n,
            })
        } else {
            Ok(n)
        }
    }
    fn write(&self, a: u64, b: &[u8]) -> Result<usize> {
        let offset = (a - 0x1000) as usize;
        self.data.lock().unwrap()[offset..offset + b.len()].copy_from_slice(b);
        Ok(b.len())
    }
}
fn options() -> ScanOptions {
    ScanOptions {
        start: 0x1000,
        end: 0x3000,
        workers: 1,
        chunk_size: 512,
        ..Default::default()
    }
}
fn request(path: &Path, mode: SnapshotMode, sampling: SamplingMode) -> SnapshotRequest {
    let source = if mode == SnapshotMode::MemoryRegions {
        SnapshotSource::Regions { options: options() }
    } else {
        SnapshotSource::Scan {
            value_type: ValueType::U32,
            query: ScanQuery::exact("100"),
            options: options(),
        }
    };
    let mut r = SnapshotRequest::new(path.into(), mode, source);
    r.sampling = sampling;
    r.workers = 1;
    r.chunk_size = 512;
    if mode == SnapshotMode::CandidateWindows {
        r.before = Some(16);
        r.after = Some(16);
    }
    r
}
fn capture(ctx: &ScriptContext, r: &SnapshotRequest) -> SnapshotReport {
    capture_snapshot(ctx, r, None, &SnapshotProgress::default()).unwrap()
}
fn samples(reader: &SnapshotReader, frame: u64) -> Vec<SnapshotSample> {
    let mut out = Vec::new();
    reader
        .visit(frame, &Cancellation::default(), |s| {
            out.push(s);
            Ok(())
        })
        .unwrap();
    out
}

#[test]
fn six_modes_preserve_fixed_membership_and_rediscover_new_addresses() {
    for width in [4, 8] {
        for mode in [
            SnapshotMode::ExactPool,
            SnapshotMode::CandidateWindows,
            SnapshotMode::MemoryRegions,
        ] {
            for sampling in [SamplingMode::Fixed, SamplingMode::Rediscover] {
                let temp = tempfile::tempdir().unwrap();
                let m = Memory::new(width);
                let ctx = ScriptContext::new(m.clone());
                let mut r = request(&temp.path().join("dataset.cersnap"), mode, sampling);
                assert!(capture(&ctx, &r).complete);
                m.move_value();
                r.append = true;
                assert_eq!(capture(&ctx, &r).total_frames, 2);
                let reader = SnapshotReader::open(&r.output).unwrap();
                reader.verify().unwrap();
                let first = samples(&reader, 0);
                let second = samples(&reader, 1);
                if mode != SnapshotMode::MemoryRegions {
                    assert_eq!(first.len(), 1);
                    assert_eq!(second.len(), 1);
                    assert_eq!(first[0].address, 0x1040);
                    if sampling == SamplingMode::Fixed {
                        assert_eq!(second[0].address, 0x1040);
                        assert_eq!(second[0].value.as_deref(), Some("200"));
                        if mode == SnapshotMode::ExactPool {
                            assert_eq!(second[0].matches, Some(false));
                        }
                    } else {
                        assert_eq!(second[0].address, 0x2040);
                        assert_eq!(second[0].value.as_deref(), Some("100"));
                    }
                }
                let mut output = Vec::new();
                let diff = diff_snapshots(
                    &reader,
                    0,
                    &reader,
                    1,
                    &mut output,
                    &Cancellation::default(),
                )
                .unwrap();
                assert!(diff.changed + diff.added > 0);
            }
        }
    }
}
#[test]
fn rediscovery_exports_scan_bytes_without_rereading() {
    let temp = tempfile::tempdir().unwrap();
    let m = Memory::new(8);
    let ctx = ScriptContext::new(m.clone());
    let mut r = request(
        &temp.path().join("pool"),
        SnapshotMode::ExactPool,
        SamplingMode::Rediscover,
    );
    r.chunk_size = 8192;
    m.change_after_read.store(true, Ordering::Relaxed);
    capture(&ctx, &r);
    assert_eq!(m.reads.load(Ordering::Relaxed), 1);
    let reader = SnapshotReader::open(&r.output).unwrap();
    reader.verify().unwrap();
    assert_eq!(samples(&reader, 0)[0].value.as_deref(), Some("100"));
}
#[test]
fn pinned_view_outlives_scanner_and_current_scan_cannot_rediscover() {
    let temp = tempfile::tempdir().unwrap();
    let m = Memory::new(8);
    let ctx = ScriptContext::new(m.clone());
    let mut opts = options();
    opts.snapshot_root = temp.path().join("scans");
    let mut scan = ScanSession::new(m.clone(), ValueType::U32, opts);
    scan.first(ScanQuery::exact("100"), &ctx.cancel).unwrap();
    let view = scan.view().unwrap();
    m.move_value();
    scan.next(ScanQuery::exact("100"), &ctx.cancel).unwrap();
    drop(scan);
    let mut addresses = Vec::new();
    view.visit(&ctx.cancel, |a, b| {
        addresses.push((a, b.to_vec()));
        Ok(())
    })
    .unwrap();
    assert_eq!(addresses, vec![(0x1040, 100_u32.to_le_bytes().to_vec())]);
    let mut r = request(
        &temp.path().join("pool"),
        SnapshotMode::ExactPool,
        SamplingMode::Fixed,
    );
    r.source = SnapshotSource::CurrentScan;
    capture_snapshot(&ctx, &r, Some(view.clone()), &SnapshotProgress::default()).unwrap();
    assert_eq!(
        samples(&SnapshotReader::open(&r.output).unwrap(), 0)[0]
            .value
            .as_deref(),
        Some("200")
    );
    r.output = temp.path().join("bad");
    r.sampling = SamplingMode::Rediscover;
    assert!(capture_snapshot(&ctx, &r, Some(view), &SnapshotProgress::default()).is_err());
}
#[test]
fn holes_are_invalid_and_incomplete_rediscovery_does_not_claim_removal() {
    let temp = tempfile::tempdir().unwrap();
    let m = Memory::new(8);
    m.move_value();
    let ctx = ScriptContext::new(m.clone());
    let mut r = request(
        &temp.path().join("pool"),
        SnapshotMode::ExactPool,
        SamplingMode::Rediscover,
    );
    capture(&ctx, &r);
    m.hole.store(true, Ordering::Relaxed);
    r.append = true;
    assert!(!capture(&ctx, &r).complete);
    let reader = SnapshotReader::open(&r.output).unwrap();
    reader.verify().unwrap();
    let stats = diff_snapshots(&reader, 0, &reader, 1, &mut Vec::new(), &ctx.cancel).unwrap();
    assert_eq!(stats.removed, 0);
    assert_eq!(stats.unconfirmed, 1);
    let mut fixed = request(
        &temp.path().join("fixed"),
        SnapshotMode::ExactPool,
        SamplingMode::Fixed,
    );
    m.hole.store(false, Ordering::Relaxed);
    capture(&ctx, &fixed);
    m.hole.store(true, Ordering::Relaxed);
    fixed.append = true;
    assert!(!capture(&ctx, &fixed).complete);
    let reader = SnapshotReader::open(&fixed.output).unwrap();
    reader.verify().unwrap();
    assert!(samples(&reader, 1)[0].value.is_none());
    let mut events = Vec::new();
    let stats = diff_snapshots(&reader, 0, &reader, 1, &mut events, &ctx.cancel).unwrap();
    assert_eq!(stats.changed, 1);
    let event: serde_json::Value = serde_json::from_slice(&events).unwrap();
    let changes = event["changes"].as_array().unwrap();
    assert!(changes.contains(&serde_json::json!("validity")));
    assert!(!changes.contains(&serde_json::json!("value")));
}
#[test]
fn overlap_sources_ct_movement_and_window_diff() {
    let temp = tempfile::tempdir().unwrap();
    let m = Memory::new(8);
    let ctx = ScriptContext::new(m.clone());
    let a = ctx
        .table
        .lock()
        .unwrap()
        .add("A", ValueType::U32, "1040", None)
        .unwrap();
    ctx.table
        .lock()
        .unwrap()
        .add("B", ValueType::U32, "1044", None)
        .unwrap();
    let mut r = request(
        &temp.path().join("windows"),
        SnapshotMode::CandidateWindows,
        SamplingMode::Rediscover,
    );
    r.source = SnapshotSource::Table { ids: vec![] };
    let report = capture(&ctx, &r);
    assert_eq!(report.last.requested_bytes, 40);
    assert_eq!(report.last.records, 2);
    ctx.table.lock().unwrap().set(a, "address", "2040").unwrap();
    r.append = true;
    capture(&ctx, &r);
    let reader = SnapshotReader::open(&r.output).unwrap();
    reader.verify().unwrap();
    let mut output = Vec::new();
    let diff = diff_snapshots(&reader, 0, &reader, 1, &mut output, &ctx.cancel).unwrap();
    assert_eq!(diff.changed, 1);
    assert!(String::from_utf8(output).unwrap().contains("address"));
}
#[test]
fn address_file_refresh_cancel_and_process_identity_are_enforced() {
    let temp = tempfile::tempdir().unwrap();
    let m = Memory::new(8);
    let ctx = ScriptContext::new(m.clone());
    let file = temp.path().join("addresses.jsonl");
    std::fs::write(
        &file,
        "{\"id\":\"a\",\"address\":\"1040\",\"value_type\":\"u32\"}\n",
    )
    .unwrap();
    let mut r = request(
        &temp.path().join("windows"),
        SnapshotMode::CandidateWindows,
        SamplingMode::Rediscover,
    );
    r.source = SnapshotSource::Addresses { path: file.clone() };
    capture(&ctx, &r);
    std::fs::write(
        &file,
        "{\"id\":\"a\",\"address\":\"2040\",\"value_type\":\"u32\"}\n",
    )
    .unwrap();
    r.append = true;
    capture(&ctx, &r);
    assert_eq!(
        samples(&SnapshotReader::open(&r.output).unwrap(), 1)[0].address,
        0x2040
    );
    *m.cancel.lock().unwrap() = Some(ctx.cancel.clone());
    assert!(matches!(
        capture_snapshot(&ctx, &r, None, &SnapshotProgress::default()),
        Err(Error::Cancelled)
    ));
    ctx.cancel.reset();
    *m.cancel.lock().unwrap() = None;
    assert_eq!(
        SnapshotReader::open(&r.output)
            .unwrap()
            .manifest
            .frames
            .len(),
        2
    );
    m.identity.store(43, Ordering::Relaxed);
    assert!(capture_snapshot(&ctx, &r, None, &SnapshotProgress::default()).is_err());
}
#[test]
fn corruption_and_single_writer_lock_are_detected() {
    let temp = tempfile::tempdir().unwrap();
    let ctx = ScriptContext::new(Memory::new(8));
    let mut r = request(
        &temp.path().join("pool"),
        SnapshotMode::ExactPool,
        SamplingMode::Fixed,
    );
    capture(&ctx, &r);
    r.append = true;
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(r.output.join(".writer.lock"))
        .unwrap();
    lock.try_lock().unwrap();
    assert!(capture_snapshot(&ctx, &r, None, &SnapshotProgress::default()).is_err());
    drop(lock);
    let reader = SnapshotReader::open(&r.output).unwrap();
    let pool = r
        .output
        .join(&reader.manifest.frames[0].directory)
        .join("pool.bin");
    std::fs::write(pool, b"broken").unwrap();
    assert!(reader.verify().is_err());
}
#[test]
fn epsilon_and_signed_zero_samples_keep_actual_representations() {
    let temp = tempfile::tempdir().unwrap();
    let m = Memory::new(8);
    let ctx = ScriptContext::new(m.clone());
    {
        let mut d = m.data.lock().unwrap();
        d.fill(0xff);
        d[64..68].copy_from_slice(&100.01_f32.to_le_bytes());
        d[68..72].copy_from_slice(&(-0.0_f32).to_le_bytes());
    }
    for (name, value, epsilon, expected) in [
        ("epsilon", "100", 0.02, 100.01_f32.to_le_bytes()),
        ("zero", "0", 0.0, (-0.0_f32).to_le_bytes()),
    ] {
        let mut r = request(
            &temp.path().join(name),
            SnapshotMode::ExactPool,
            SamplingMode::Rediscover,
        );
        r.source = SnapshotSource::Scan {
            value_type: ValueType::F32,
            query: ScanQuery {
                epsilon,
                ..ScanQuery::exact(value)
            },
            options: options(),
        };
        capture(&ctx, &r);
        let reader = SnapshotReader::open(&r.output).unwrap();
        reader.verify().unwrap();
        let s = samples(&reader, 0);
        assert_eq!(s.len(), 1);
        assert_eq!(
            s[0].bytes,
            expected
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        );
    }
}

#[test]
fn large_candidate_samples_remain_diffable() {
    for (ty, width, chunk) in [
        ("bytes", 3 * 1024 * 1024, 4 * 1024 * 1024),
        ("utf8", 3 * 1024 * 1024, 4 * 1024 * 1024),
        ("utf16", 3 * 1024 * 1024, 4 * 1024 * 1024),
        ("bytes", 16 * 1024 * 1024, 16 * 1024 * 1024),
    ] {
        check_large_candidate_diff(ty, width, chunk);
    }
}

fn check_large_candidate_diff(ty: &str, width: usize, chunk: usize) {
    let temp = tempfile::tempdir().unwrap();
    let memory = Memory::with_size(8, width);
    {
        let mut data = memory.data.lock().unwrap();
        data.fill(1);
        if ty == "utf16" {
            for pair in data.as_chunks_mut::<2>().0 {
                pair[1] = 0;
            }
        }
    }
    let ctx = ScriptContext::new(memory.clone());
    let addresses = temp.path().join("addresses.jsonl");
    std::fs::write(
        &addresses,
        format!(
            "{{\"address\":\"0x1000\",\"value_type\":\"{ty}\",\"length\":{width},\"id\":\"z-large\"}}\n\
             {{\"address\":\"0x1008\",\"value_type\":\"u8\",\"id\":\"a-small\"}}\n"
        ),
    )
    .unwrap();
    let mut r = request(
        &temp.path().join("large.cersnap"),
        SnapshotMode::CandidateWindows,
        SamplingMode::Fixed,
    );
    r.source = SnapshotSource::Addresses { path: addresses };
    r.before = Some(0);
    r.after = Some(0);
    r.chunk_size = chunk;
    assert!(capture(&ctx, &r).complete);
    let reader = SnapshotReader::open(&r.output).unwrap();
    reader.verify().unwrap();
    let stats = diff_snapshots(
        &reader,
        0,
        &reader,
        0,
        &mut std::io::sink(),
        &Cancellation::default(),
    )
    .unwrap();
    assert_eq!(stats.unchanged, 2);
    assert_eq!(stats.changed, 0);
    // Exercise serialized change events as well as the no-output self diff.
    // The smaller fixture keeps the test's output parser memory bounded.
    if ty == "bytes" && width == 3 * 1024 * 1024 {
        memory.data.lock().unwrap()[width - 1] = 2;
        r.append = true;
        capture(&ctx, &r);
        let reader = SnapshotReader::open(&r.output).unwrap();
        let mut output = Vec::new();
        let stats = diff_snapshots(&reader, 0, &reader, 1, &mut output, &ctx.cancel).unwrap();
        assert_eq!((stats.changed, stats.unchanged), (1, 1));
        let event: serde_json::Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(event["kind"], "changed");
        assert_eq!(event["changes"], serde_json::json!(["value", "window"]));
        assert!(event["before"]["bytes"].as_str().unwrap().ends_with("01"));
        assert!(event["after"]["bytes"].as_str().unwrap().ends_with("02"));
        assert!(event["before"]["value"].as_str().unwrap().ends_with("01"));
        assert!(event["after"]["value"].as_str().unwrap().ends_with("02"));
        assert_eq!(event["before"]["source"]["key"], "file:z-large");
        assert_eq!(
            event["before"]["valid"].as_str().unwrap(),
            "01".repeat(width)
        );
    }
}

#[test]
fn serial_multiframe_schedule_and_cancellation_preserve_published_frames() {
    let temp = tempfile::tempdir().unwrap();
    let m = Memory::new(8);
    let ctx = ScriptContext::new(m.clone());
    let mut r = request(
        &temp.path().join("timed"),
        SnapshotMode::ExactPool,
        SamplingMode::Fixed,
    );
    r.frames = 2;
    r.interval_ms = 20;
    let result = capture(&ctx, &r);
    assert_eq!(result.frames_written, 2);
    let reader = SnapshotReader::open(&r.output).unwrap();
    reader.verify().unwrap();
    let first = reader.frame(0).unwrap();
    let second = reader.frame(1).unwrap();
    assert_eq!(second.scheduled_us - first.scheduled_us, 20000);
    assert!(second.started_us >= first.finished_us);
    r.append = true;
    r.interval_ms = 60000;
    let cancel = ctx.cancel.clone();
    let progress = Arc::new(SnapshotProgress::default());
    let published = progress.clone();
    let trigger = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while std::time::Instant::now() < deadline {
            if cancel.is_cancelled() {
                return false;
            }
            // Capture increments this only after the manifest is published.
            // Do not poll/open the manifest while Windows is replacing it.
            if published.frames.load(Ordering::Relaxed) == 1 {
                cancel.cancel();
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        cancel.cancel();
        false
    });
    let result = capture_snapshot(&ctx, &r, None, &progress);
    if !matches!(result, Err(Error::Cancelled)) {
        ctx.cancel.cancel();
    }
    let triggered = trigger.join().unwrap();
    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    assert!(triggered, "third frame was not published");
    assert_eq!(progress.frames.load(Ordering::Relaxed), 1);
    assert_eq!(
        SnapshotReader::open(&r.output)
            .unwrap()
            .manifest
            .frames
            .len(),
        3
    );
}

#[test]
fn nan_integer_boundaries_empty_sets_and_window_boundaries() {
    let temp = tempfile::tempdir().unwrap();
    let m = Memory::new(8);
    let ctx = ScriptContext::new(m.clone());
    for (name, ty, value, bytes) in [
        (
            "u64",
            ValueType::U64,
            u64::MAX.to_string(),
            u64::MAX.to_le_bytes().to_vec(),
        ),
        (
            "i64",
            ValueType::I64,
            i64::MIN.to_string(),
            i64::MIN.to_le_bytes().to_vec(),
        ),
    ] {
        m.data.lock().unwrap().fill(0);
        m.data.lock().unwrap()[64..72].copy_from_slice(&bytes);
        let mut r = request(
            &temp.path().join(name),
            SnapshotMode::ExactPool,
            SamplingMode::Rediscover,
        );
        r.source = SnapshotSource::Scan {
            value_type: ty,
            query: ScanQuery::exact(value),
            options: options(),
        };
        assert_eq!(capture(&ctx, &r).last.records, 1);
        let reader = SnapshotReader::open(&r.output).unwrap();
        reader.verify().unwrap();
        assert_eq!(
            samples(&reader, 0)[0].bytes,
            bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()
        );
    }
    m.data.lock().unwrap().fill(0xff);
    m.data.lock().unwrap()[64..68].copy_from_slice(&1.0_f32.to_le_bytes());
    let mut r = request(
        &temp.path().join("nan"),
        SnapshotMode::ExactPool,
        SamplingMode::Fixed,
    );
    r.source = SnapshotSource::Scan {
        value_type: ValueType::F32,
        query: ScanQuery::exact("1"),
        options: options(),
    };
    capture(&ctx, &r);
    m.data.lock().unwrap()[64..68].copy_from_slice(&0x7fc01234_u32.to_le_bytes());
    r.append = true;
    assert_eq!(capture(&ctx, &r).last.matching_records, 0);
    let reader = SnapshotReader::open(&r.output).unwrap();
    reader.verify().unwrap();
    assert_eq!(samples(&reader, 1)[0].bytes, "3412c07f");
    r.output = temp.path().join("empty");
    r.append = false;
    r.sampling = SamplingMode::Rediscover;
    assert_eq!(capture(&ctx, &r).last.records, 0);
    SnapshotReader::open(&r.output).unwrap().verify().unwrap();
    let file = temp.path().join("edge.jsonl");
    std::fs::write(&file, "{\"address\":\"1000\",\"value_type\":\"u32\"}\n").unwrap();
    r = request(
        &temp.path().join("underflow"),
        SnapshotMode::CandidateWindows,
        SamplingMode::Fixed,
    );
    r.source = SnapshotSource::Addresses { path: file };
    r.before = Some(0x1001);
    assert!(capture_snapshot(&ctx, &r, None, &SnapshotProgress::default()).is_err());
    assert!(!r.output.join("manifest.json").exists());
}

#[test]
fn incomplete_seed_stays_incomplete_and_disk_failure_preserves_history() {
    let temp = tempfile::tempdir().unwrap();
    let m = Memory::new(8);
    let ctx = ScriptContext::new(m.clone());
    m.hole.store(true, Ordering::Relaxed);
    let mut scan = ScanSession::new(m.clone(), ValueType::U32, options());
    scan.first(ScanQuery::exact("100"), &ctx.cancel).unwrap();
    m.hole.store(false, Ordering::Relaxed);
    let mut r = request(
        &temp.path().join("pool"),
        SnapshotMode::ExactPool,
        SamplingMode::Fixed,
    );
    r.source = SnapshotSource::CurrentScan;
    let result = capture_snapshot(
        &ctx,
        &r,
        Some(scan.view().unwrap()),
        &SnapshotProgress::default(),
    )
    .unwrap();
    assert!(!result.complete);
    assert!(result.last.capture_complete);
    assert!(!result.last.discovery_complete);
    r.append = true;
    assert!(
        !capture_snapshot(&ctx, &r, None, &SnapshotProgress::default())
            .unwrap()
            .complete
    );
    // A destination that cannot be a directory fails before publication.
    let blocked = temp.path().join("file.cersnap");
    std::fs::write(&blocked, b"occupied").unwrap();
    r.output = blocked;
    r.append = false;
    assert!(
        capture_snapshot(
            &ctx,
            &r,
            Some(scan.view().unwrap()),
            &SnapshotProgress::default()
        )
        .is_err()
    );
    let reader = SnapshotReader::open(temp.path().join("pool")).unwrap();
    reader.verify().unwrap();
    assert_eq!(reader.manifest.frames.len(), 2);
}

#[test]
fn ct_pointer_moves_and_region_membership_follow_sampling_policy() {
    let temp = tempfile::tempdir().unwrap();
    for sampling in [SamplingMode::Fixed, SamplingMode::Rediscover] {
        let m = Memory::new(8);
        let ctx = ScriptContext::new(m.clone());
        m.write(0x1080, &0x1040_u64.to_le_bytes()).unwrap();
        ctx.table
            .lock()
            .unwrap()
            .add("pointer", ValueType::U32, "[1080]", None)
            .unwrap();
        let mut r = request(
            &temp.path().join(format!("ct-{sampling:?}")),
            SnapshotMode::CandidateWindows,
            sampling,
        );
        r.source = SnapshotSource::Table { ids: vec![] };
        capture(&ctx, &r);
        m.write(0x1080, &0x2040_u64.to_le_bytes()).unwrap();
        r.append = true;
        capture(&ctx, &r);
        let reader = SnapshotReader::open(&r.output).unwrap();
        reader.verify().unwrap();
        assert_eq!(
            samples(&reader, 1)[0].address,
            if sampling == SamplingMode::Fixed {
                0x1040
            } else {
                0x2040
            }
        );
        let mut r = request(
            &temp.path().join(format!("region-{sampling:?}")),
            SnapshotMode::MemoryRegions,
            sampling,
        );
        capture(&ctx, &r);
        m.region_size.store(4096, Ordering::Relaxed);
        r.append = true;
        assert_eq!(
            capture(&ctx, &r).last.requested_bytes,
            if sampling == SamplingMode::Fixed {
                8192
            } else {
                4096
            }
        );
    }
}

#[test]
fn windows_across_pages_keep_byte_validity_and_unpublished_frames_are_ignored() {
    let temp = tempfile::tempdir().unwrap();
    let m = Memory::new(8);
    let ctx = ScriptContext::new(m.clone());
    let file = temp.path().join("addresses.jsonl");
    std::fs::write(&file, "{\"address\":\"1FFE\",\"value_type\":\"u64\"}\n").unwrap();
    m.write(0x1ffe, &u64::MAX.to_le_bytes()).unwrap();
    m.hole.store(true, Ordering::Relaxed);
    let mut r = request(
        &temp.path().join("window"),
        SnapshotMode::CandidateWindows,
        SamplingMode::Fixed,
    );
    r.source = SnapshotSource::Addresses { path: file };
    r.before = Some(0);
    r.after = Some(0);
    assert!(!capture(&ctx, &r).complete);
    let reader = SnapshotReader::open(&r.output).unwrap();
    reader.verify().unwrap();
    let s = samples(&reader, 0);
    assert_eq!(s[0].valid, "0101000000000000");
    assert!(s[0].value.is_none());
    std::fs::create_dir(r.output.join(".pending-crash")).unwrap();
    std::fs::write(r.output.join(".pending-crash/frame.json"), b"incomplete").unwrap();
    std::fs::create_dir(r.output.join("frame-unreferenced")).unwrap();
    reader.verify().unwrap();
    assert_eq!(reader.manifest.frames.len(), 1);
}

#[cfg(windows)]
#[test]
fn failed_manifest_publication_keeps_previous_frames_and_can_retry() {
    use std::os::windows::fs::OpenOptionsExt;
    let temp = tempfile::tempdir().unwrap();
    let ctx = ScriptContext::new(Memory::new(8));
    let mut r = request(
        &temp.path().join("pool"),
        SnapshotMode::ExactPool,
        SamplingMode::Fixed,
    );
    capture(&ctx, &r);
    r.append = true;
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(3)
        .open(r.output.join("manifest.json"))
        .unwrap();
    assert!(capture_snapshot(&ctx, &r, None, &SnapshotProgress::default()).is_err());
    let reader = SnapshotReader::open(&r.output).unwrap();
    reader.verify().unwrap();
    assert_eq!(reader.manifest.frames.len(), 1);
    drop(held);
    assert_eq!(capture(&ctx, &r).total_frames, 2);
    SnapshotReader::open(&r.output).unwrap().verify().unwrap();
}

#[test]
fn region_diff_aligns_common_bytes_across_different_block_boundaries() {
    let temp = tempfile::tempdir().unwrap();
    let m = Memory::new(8);
    let ctx = ScriptContext::new(m.clone());
    let left = request(
        &temp.path().join("left"),
        SnapshotMode::MemoryRegions,
        SamplingMode::Fixed,
    );
    capture(&ctx, &left);
    m.write(0x2000, &[1, 2, 3]).unwrap();
    let mut right = request(
        &temp.path().join("right"),
        SnapshotMode::MemoryRegions,
        SamplingMode::Fixed,
    );
    right.source = SnapshotSource::Regions {
        options: ScanOptions {
            start: 0x1801,
            end: 0x2801,
            ..options()
        },
    };
    capture(&ctx, &right);
    let l = SnapshotReader::open(&left.output).unwrap();
    let r = SnapshotReader::open(&right.output).unwrap();
    let stats = diff_snapshots(&l, 0, &r, 0, &mut Vec::new(), &ctx.cancel).unwrap();
    assert_eq!(stats.unit, "bytes");
    assert_eq!(stats.removed, 4096);
    assert_eq!(stats.added, 0);
    assert_eq!(stats.changed, 3);
    assert_eq!(stats.unchanged, 4093);
    m.hole.store(true, Ordering::Relaxed);
    right.append = true;
    assert!(!capture(&ctx, &right).complete);
    let r = SnapshotReader::open(&right.output).unwrap();
    let mut events = Vec::new();
    let stats = diff_snapshots(&r, 0, &r, 1, &mut events, &ctx.cancel).unwrap();
    assert_eq!(stats.changed, 2049);
    assert_eq!(stats.added + stats.removed, 0);
    assert!(String::from_utf8(events).unwrap().contains("validity"));
}

#[test]
fn window_metadata_handles_unresolved_and_empty_wow64_ranges() {
    let temp = tempfile::tempdir().unwrap();
    let ctx = ScriptContext::new(Memory::new(4));
    let request = request(
        &temp.path().join("metadata"),
        SnapshotMode::CandidateWindows,
        SamplingMode::Fixed,
    );
    capture(&ctx, &request);
    let reader = SnapshotReader::open(&request.output).unwrap();
    reader.verify().unwrap();
    let unresolved = reader.window_regions(0, u64::MAX, 0).unwrap();
    assert_eq!(unresolved.region_metadata_complete, Some(false));
    assert!(unresolved.regions.is_empty());
    assert!(unresolved.region_query_errors.is_empty());
    assert_eq!(
        reader
            .window_regions(0, 1 << 32, 0)
            .unwrap()
            .region_metadata_complete,
        Some(true)
    );
    assert!(reader.window_regions(0, u64::MAX, 1).is_err());
    assert!(reader.window_regions(0, 1 << 32, 1).is_err());
}

#[test]
fn v3_fixed_windows_refresh_region_metadata_and_export_full_bounds() {
    let temp = tempfile::tempdir().unwrap();
    let memory = Memory::new(8);
    let ctx = ScriptContext::new(memory.clone());
    let mut r = request(
        &temp.path().join("metadata"),
        SnapshotMode::CandidateWindows,
        SamplingMode::Fixed,
    );
    assert!(capture(&ctx, &r).complete);
    let reader = SnapshotReader::open(&r.output).unwrap();
    assert_eq!(reader.manifest.version, 3);
    let first = reader.window_regions(0, 0x1040, 4).unwrap();
    assert_eq!(first.region_metadata_complete, Some(true));
    assert_eq!(
        (first.regions[0].base, first.regions[0].size),
        (0x1000, 8192)
    );
    memory.region_protect.store(2, Ordering::Relaxed);
    r.append = true;
    assert!(capture(&ctx, &r).complete);
    memory.region_state.store(0x2000, Ordering::Relaxed);
    assert!(capture(&ctx, &r).complete);
    memory.region_state.store(0x10000, Ordering::Relaxed);
    assert!(capture(&ctx, &r).complete);
    let reader = SnapshotReader::open(&r.output).unwrap();
    reader.verify().unwrap();
    for (i, state, mask) in [
        (0, 0x1000, 31),
        (1, 0x1000, 31),
        (2, 0x2000, 29),
        (3, 0x10000, 1),
    ] {
        let frame = reader.frame(i).unwrap();
        let raw = frame.regions[0].win32.unwrap();
        assert_eq!((raw.state, raw.valid_fields), (state, mask));
        assert_eq!(raw.protect, if i == 0 { 4 } else { 2 });
        assert!(frame.region_query.unwrap().errors.is_empty());
    }
    let mut jsonl = Vec::new();
    reader
        .export(1, "jsonl", &mut jsonl, &Cancellation::default())
        .unwrap();
    let row: serde_json::Value =
        serde_json::from_str(std::str::from_utf8(&jsonl).unwrap().lines().next().unwrap()).unwrap();
    assert_eq!(row["regions"][0]["base"], "0x0000000000001000");
    assert_eq!(row["regions"][0]["win32"]["protect"], 2);
    assert_eq!(row["region_metadata_complete"], true);
    let mut csv = Vec::new();
    reader
        .export(1, "csv", &mut csv, &Cancellation::default())
        .unwrap();
    assert!(
        String::from_utf8(csv)
            .unwrap()
            .lines()
            .next()
            .unwrap()
            .ends_with("regions,region_query_errors,region_metadata_complete")
    );
}

#[test]
fn v3_query_failure_keeps_bytes_and_publishes_explicit_gaps() {
    let temp = tempfile::tempdir().unwrap();
    let memory = Memory::new(8);
    memory.region_size.store(4096, Ordering::Relaxed);
    memory.query_fail_at.store(0x2000, Ordering::Relaxed);
    let ctx = ScriptContext::new(memory);
    let file = temp.path().join("addresses.jsonl");
    std::fs::write(
        &file,
        r#"{"address":"1FFE","value_type":"u64"}
"#,
    )
    .unwrap();
    let mut r = request(
        &temp.path().join("partial"),
        SnapshotMode::CandidateWindows,
        SamplingMode::Fixed,
    );
    r.source = SnapshotSource::Addresses { path: file };
    r.before = Some(0);
    r.after = Some(0);
    let report = capture(&ctx, &r);
    assert!(!report.complete);
    assert!(report.last.capture_complete);
    assert_eq!(report.last.region_metadata_complete, Some(false));
    let reader = SnapshotReader::open(&r.output).unwrap();
    reader.verify().unwrap();
    let result = reader.window_regions(0, 0x1ffe, 8).unwrap();
    assert_eq!(result.regions.len(), 1);
    assert_eq!(result.regions[0].size, 4096);
    assert_eq!(result.region_query_errors[0].start, 0x2000);
    assert_eq!(result.region_query_errors[0].end, 0x2006);
    assert_eq!(result.region_query_errors[0].win32_code, Some(5));
    assert_eq!(
        reader
            .window_regions(0, 0x1ffe, 2)
            .unwrap()
            .region_metadata_complete,
        Some(true)
    );
    assert!(samples(&reader, 0)[0].value.is_some());
}
