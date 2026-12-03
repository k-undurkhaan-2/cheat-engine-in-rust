use ce_core::*;
use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex},
};

struct Memory {
    data: Mutex<Vec<u8>>,
    base: u64,
    module: u64,
    width: usize,
    identity: u64,
}
impl MemoryAccess for Memory {
    fn query_region(&self, address: u64) -> Result<MemoryRegion> {
        let (base, size, state) = if address < self.base {
            (0, self.base, 0x10000)
        } else {
            (self.base, self.data.lock().unwrap().len() as u64, 0x1000)
        };
        Ok(MemoryRegion::from_win32(
            base,
            size,
            Win32RegionMetadata {
                state,
                protect: 4,
                r#type: 0x20000,
                allocation_base: self.base,
                allocation_protect: 4,
                valid_fields: 0,
            },
        ))
    }
    fn pid(&self) -> u32 {
        17
    }
    fn creation_time(&self) -> Result<u64> {
        Ok(self.identity)
    }
    fn pointer_width(&self) -> usize {
        self.width
    }
    fn is_alive(&self) -> bool {
        true
    }
    fn modules(&self) -> Result<Vec<ModuleInfo>> {
        Ok(vec![ModuleInfo {
            name: "test.exe".into(),
            base: self.module,
            size: 64,
        }])
    }
    fn regions(&self) -> Result<Vec<MemoryRegion>> {
        Ok(vec![MemoryRegion {
            base: self.base,
            size: self.data.lock().unwrap().len() as u64,
            readable: true,
            writable: true,
            executable: false,
            copy_on_write: Some(false),
            kind: RegionKind::Private,
            win32: None,
        }])
    }
    fn read_into(&self, address: u64, bytes: &mut [u8]) -> Result<usize> {
        let data = self.data.lock().unwrap();
        let offset = address
            .checked_sub(self.base)
            .ok_or_else(|| invalid("outside fixture"))? as usize;
        let Some(source) = data.get(offset..offset + bytes.len()) else {
            return Err(invalid("outside fixture"));
        };
        bytes.copy_from_slice(source);
        Ok(bytes.len())
    }
    fn write(&self, address: u64, bytes: &[u8]) -> Result<usize> {
        let mut data = self.data.lock().unwrap();
        let offset = (address - self.base) as usize;
        data[offset..offset + bytes.len()].copy_from_slice(bytes);
        Ok(bytes.len())
    }
}
fn memory(width: usize, base: u64, identity: u64) -> Arc<Memory> {
    Arc::new(Memory {
        data: Mutex::new(vec![0; 256]),
        base,
        module: base,
        width,
        identity,
    })
}
fn pointer(m: &Memory, slot: u64, value: u64) {
    m.write(slot, &value.to_le_bytes()[..m.width]).unwrap();
}
fn map(m: &Memory, path: &std::path::Path, alignment: usize) -> PointerMap {
    PointerMap::capture(
        m,
        &PointerMapRequest {
            output: path.into(),
            options: ScanOptions {
                alignment: Some(alignment),
                chunk_size: 13,
                ..Default::default()
            },
        },
        &Cancellation::default(),
        &PointerProgress::default(),
    )
    .unwrap()
}
fn key(path: &PointerPath) -> String {
    serde_json::to_string(path).unwrap()
}

struct ControlledMemory {
    memory: Arc<Memory>,
    missing: bool,
    missing_modules: bool,
    cancel: Option<Cancellation>,
    collide: Option<std::path::PathBuf>,
}
impl MemoryAccess for ControlledMemory {
    fn pid(&self) -> u32 {
        self.memory.pid()
    }
    fn creation_time(&self) -> Result<u64> {
        self.memory.creation_time()
    }
    fn pointer_width(&self) -> usize {
        self.memory.pointer_width()
    }
    fn is_alive(&self) -> bool {
        true
    }
    fn regions(&self) -> Result<Vec<MemoryRegion>> {
        self.memory.regions()
    }
    fn modules(&self) -> Result<Vec<ModuleInfo>> {
        if self.missing_modules {
            Ok(vec![])
        } else {
            self.memory.modules()
        }
    }
    fn write(&self, a: u64, b: &[u8]) -> Result<usize> {
        self.memory.write(a, b)
    }
    fn read_into(&self, a: u64, b: &mut [u8]) -> Result<usize> {
        if let Some(cancel) = &self.cancel {
            cancel.cancel();
        }
        if let Some(path) = &self.collide {
            std::fs::create_dir_all(path)?;
            std::fs::write(path.join("keep"), b"published")?;
        }
        if self.missing {
            Ok(0)
        } else {
            self.memory.read_into(a, b)
        }
    }
}

#[test]
fn partial_sources_missing_modules_empty_results_and_failed_publication() {
    let temp = tempfile::tempdir().unwrap();
    let m = memory(8, 0x1000, 1);
    pointer(&m, 0x1000, 0x10E0);
    let full = map(&m, &temp.path().join("full"), 8);
    let mut request = PointerScanRequest {
        output: temp.path().join("paths"),
        target: 0x10E0,
        max_depth: 1,
        max_offset: 0,
        ..Default::default()
    };
    let old = scan_pointers(
        &full,
        &request,
        &Cancellation::default(),
        &PointerProgress::default(),
    )
    .unwrap();
    assert_eq!(old.info.report.records, 1);
    for (name, missing, missing_modules) in [("holes", true, false), ("module", false, true)] {
        let controlled = ControlledMemory {
            memory: m.clone(),
            missing,
            missing_modules,
            cancel: None,
            collide: None,
        };
        let graph = PointerMap::capture(
            &controlled,
            &PointerMapRequest {
                output: temp.path().join(name),
                ..Default::default()
            },
            &Cancellation::default(),
            &PointerProgress::default(),
        )
        .unwrap();
        assert_eq!(graph.info.complete, !missing);
        request.output = temp.path().join(format!("{name}-rescan"));
        let result = rescan_pointers(
            &old,
            &graph,
            &request,
            &Cancellation::default(),
            &PointerProgress::default(),
        )
        .unwrap();
        assert_eq!(result.info.report.unconfirmed, 1);
        assert_eq!(result.info.report.mismatched, 0);
    }
    request.output = temp.path().join("empty");
    request.target = 0xDEADBEEF;
    let empty = scan_pointers(
        &full,
        &request,
        &Cancellation::default(),
        &PointerProgress::default(),
    )
    .unwrap();
    empty.verify(&Cancellation::default()).unwrap();
    assert!(empty.page(0, 20).unwrap().is_empty());
    request.output = temp.path().join("mismatch");
    let mismatch = rescan_pointers(
        &old,
        &full,
        &request,
        &Cancellation::default(),
        &PointerProgress::default(),
    )
    .unwrap();
    assert_eq!(mismatch.info.report.mismatched, 1);
    assert_eq!(mismatch.info.report.records, 0);
    for collision in [false, true] {
        let output = temp
            .path()
            .join(if collision { "collision" } else { "cancelled" });
        let cancel = Cancellation::default();
        let controlled = ControlledMemory {
            memory: m.clone(),
            missing: false,
            missing_modules: false,
            cancel: (!collision).then(|| cancel.clone()),
            collide: collision.then(|| output.clone()),
        };
        assert!(
            PointerMap::capture(
                &controlled,
                &PointerMapRequest {
                    output: output.clone(),
                    ..Default::default()
                },
                &cancel,
                &PointerProgress::default()
            )
            .is_err()
        );
        if collision {
            assert_eq!(std::fs::read(output.join("keep")).unwrap(), b"published");
        } else {
            assert!(!output.exists());
        }
    }
    old.verify(&Cancellation::default()).unwrap();
    assert!(!std::fs::read_dir(temp.path()).unwrap().any(|e| {
        e.unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".cer-pointer-pending-")
    }));
}

#[test]
fn reverse_search_matches_forward_exhaustive_paths_and_streaming_pages() {
    for width in [4, 8] {
        let temp = tempfile::tempdir().unwrap();
        let m = memory(width, 0x1000, 3);
        let edges = [
            (0x1000, 0x1080),
            (0x1008, 0x1080),
            (0x1080, 0x10A0),
            (0x1088, 0x1000),
            (0x10A0, 0x10E0),
            (0x10A8, 0x10F0),
        ];
        for (slot, value) in edges {
            pointer(&m, slot, value);
        }
        let graph = map(&m, &temp.path().join("graph.cerptrmap"), 8);
        graph.verify(&Cancellation::default()).unwrap();
        let request = PointerScanRequest {
            output: temp.path().join("all.cerptr"),
            target: 0x10E8,
            max_depth: 4,
            min_offset: -8,
            max_offset: 8,
            ..Default::default()
        };
        let result = scan_pointers(
            &graph,
            &request,
            &Cancellation::default(),
            &PointerProgress::default(),
        )
        .unwrap();
        result.verify(&Cancellation::default()).unwrap();
        // Independent forward oracle: start at every slot, enumerate offsets,
        // and resolve the actual values rather than querying the inverse index.
        fn forward(
            m: &Memory,
            root: u64,
            slot: u64,
            target: u64,
            slots: &mut Vec<u64>,
            offsets: &mut Vec<i64>,
            found: &mut BTreeSet<String>,
        ) {
            if slots.contains(&slot)
                || slots.len() == 4
                || !(0x1000..0x1100).contains(&slot)
                || !slot.is_multiple_of(8)
            {
                return;
            }
            slots.push(slot);
            let value = read_pointer(m, slot).unwrap();
            for offset in -8_i64..=8 {
                let Some(next) = value.checked_add_signed(offset) else {
                    continue;
                };
                offsets.push(offset);
                if next == target {
                    let root = if root < 0x1040 {
                        PointerRoot::Module {
                            name: "test.exe".into(),
                            rva: root - 0x1000,
                        }
                    } else {
                        PointerRoot::Absolute {
                            address: root,
                            identity: SnapshotIdentity {
                                pid: 17,
                                creation_time: 3,
                                pointer_width: m.width,
                            },
                        }
                    };
                    found.insert(key(&PointerPath {
                        root,
                        offsets: offsets.clone(),
                    }));
                }
                forward(m, root, next, target, slots, offsets, found);
                offsets.pop();
            }
            slots.pop();
        }
        let mut expected = BTreeSet::new();
        for root in (0x1000..0x1100).step_by(8) {
            forward(
                &m,
                root,
                root,
                request.target,
                &mut Vec::new(),
                &mut Vec::new(),
                &mut expected,
            );
        }
        let mut actual = BTreeSet::new();
        result
            .visit(&Cancellation::default(), |r| {
                actual.insert(key(&r.path));
                Ok(())
            })
            .unwrap();
        assert!(!actual.is_empty());
        assert_eq!(actual, expected);
        let ct_path = temp.path().join("all.ct");
        assert_eq!(
            result
                .export(
                    &ct_path,
                    "ct",
                    0,
                    None,
                    Some(ValueType::U32),
                    &Cancellation::default()
                )
                .unwrap(),
            actual.len() as u64
        );
        let records = CheatTable::load(ct_path).unwrap().records().unwrap();
        assert_eq!(records.len(), actual.len());
        for record in records {
            assert_eq!(
                record.address.resolve(&*m, &Symbols::default()).unwrap(),
                request.target
            );
        }
        for (i, k) in actual.iter().enumerate() {
            assert_eq!(key(&result.page(i as u64, 1).unwrap()[0].path), *k);
        }
        let limited = scan_pointers(
            &graph,
            &PointerScanRequest {
                output: temp.path().join("limited.cerptr"),
                max_results: Some(2),
                ..request
            },
            &Cancellation::default(),
            &PointerProgress::default(),
        )
        .unwrap();
        assert_eq!(limited.info.report.records, 2);
        assert!(limited.info.report.truncated);
        assert!(!limited.info.report.search_complete);
    }
}

#[test]
fn restart_rescan_rebases_modules_and_preserves_unconfirmed_absolute_roots() {
    let temp = tempfile::tempdir().unwrap();
    let old = memory(8, 0x1000, 10);
    pointer(&old, 0x1000, 0x1080);
    pointer(&old, 0x1080, 0x10E0);
    let first = map(&old, &temp.path().join("first.map"), 8);
    let req = PointerScanRequest {
        output: temp.path().join("first.results"),
        target: 0x10E8,
        max_depth: 2,
        max_offset: 8,
        ..Default::default()
    };
    let results = scan_pointers(
        &first,
        &req,
        &Cancellation::default(),
        &PointerProgress::default(),
    )
    .unwrap();
    let new = memory(8, 0x3000, 11);
    pointer(&new, 0x3000, 0x3080);
    pointer(&new, 0x3080, 0x30E0);
    let second = map(&new, &temp.path().join("second.map"), 8);
    let rescanned = rescan_pointers(
        &results,
        &second,
        &PointerScanRequest {
            output: temp.path().join("second.results"),
            target: 0x30E8,
            ..req
        },
        &Cancellation::default(),
        &PointerProgress::default(),
    )
    .unwrap();
    assert!(rescanned.info.report.matched > 0);
    assert!(rescanned.info.report.unconfirmed > 0);
    let wrong_width = map(
        &memory(4, 0x3000, 11),
        &temp.path().join("wrong-width.map"),
        4,
    );
    let incompatible = rescan_pointers(
        &rescanned,
        &wrong_width,
        &PointerScanRequest {
            output: temp.path().join("wrong-width.paths"),
            target: 0x30E8,
            ..Default::default()
        },
        &Cancellation::default(),
        &PointerProgress::default(),
    )
    .unwrap();
    assert_eq!(incompatible.info.report.matched, 0);
    let recovered = rescan_pointers(
        &incompatible,
        &second,
        &PointerScanRequest {
            output: temp.path().join("recovered.paths"),
            target: 0x30E8,
            ..Default::default()
        },
        &Cancellation::default(),
        &PointerProgress::default(),
    )
    .unwrap();
    assert_eq!(recovered.info.report.matched, rescanned.info.report.matched);
    let row = rescanned
        .page(0, 100)
        .unwrap()
        .into_iter()
        .find(|r| r.status == PointerStatus::Matched)
        .unwrap();
    assert_eq!(
        row.path
            .address_expr()
            .resolve(&*new, &Symbols::default())
            .unwrap(),
        0x30E8
    );
    let mut ct = CheatTable::default();
    let id = row
        .path
        .add_to_table(&mut ct, "saved chain", ValueType::U32, None)
        .unwrap();
    let loaded = CheatTable::parse(&ct.to_xml().unwrap()).unwrap();
    assert_eq!(
        loaded
            .record(id)
            .unwrap()
            .address
            .resolve(&*new, &Symbols::default())
            .unwrap(),
        0x30E8
    );
    let context = ScriptContext::new(new);
    *context.table.lock().unwrap() = loaded;
    context.write_record(id, "123", true).unwrap();
    context.set_active(id, true).unwrap();
    context.set_active(id, false).unwrap();
    results.verify(&Cancellation::default()).unwrap();
}

#[test]
fn snapshot_and_live_maps_agree_for_unaligned_cross_block_pointers() {
    let temp = tempfile::tempdir().unwrap();
    let m = memory(8, 0x1000, 4);
    pointer(&m, 0x100B, 0x10E0);
    let live = map(&m, &temp.path().join("live.map"), 1);
    let options = ScanOptions {
        start: 0x1000,
        end: 0x1100,
        ..Default::default()
    };
    let request = SnapshotRequest {
        chunk_size: 13,
        ..SnapshotRequest::new(
            temp.path().join("source.cersnap"),
            SnapshotMode::MemoryRegions,
            SnapshotSource::Regions { options },
        )
    };
    capture_snapshot(
        &ScriptContext::new(m),
        &request,
        None,
        &SnapshotProgress::default(),
    )
    .unwrap();
    let reader = SnapshotReader::open(&request.output).unwrap();
    let offline = PointerMap::from_snapshot(
        &reader,
        0,
        &PointerMapRequest {
            output: temp.path().join("offline.map"),
            options: ScanOptions {
                alignment: Some(1),
                ..Default::default()
            },
        },
        &Cancellation::default(),
        &PointerProgress::default(),
    )
    .unwrap();
    for name in ["addresses.bin", "values.bin"] {
        assert_eq!(
            std::fs::read(live.root.join(name)).unwrap(),
            std::fs::read(offline.root.join(name)).unwrap()
        );
    }
    let req = PointerScanRequest {
        output: temp.path().join("paths"),
        target: 0x10E0,
        max_depth: 1,
        max_offset: 0,
        ..Default::default()
    };
    let results = scan_pointers(
        &offline,
        &req,
        &Cancellation::default(),
        &PointerProgress::default(),
    )
    .unwrap();
    assert!(
        results
            .page(0, 100)
            .unwrap()
            .iter()
            .any(|r| matches!(r.path.root, PointerRoot::Module { rva: 11, .. }))
    );
    let cancelled = Cancellation::default();
    cancelled.cancel();
    let output = temp.path().join("cancelled");
    assert!(
        scan_pointers(
            &offline,
            &PointerScanRequest {
                output: output.clone(),
                ..req
            },
            &cancelled,
            &PointerProgress::default()
        )
        .is_err()
    );
    assert!(!output.exists());
    std::fs::write(offline.root.join("values.bin"), [0; 16]).unwrap();
    assert!(offline.verify(&Cancellation::default()).is_err());
}
