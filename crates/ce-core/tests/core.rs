use ce_core::*;
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

struct Mock {
    data: Mutex<Vec<u8>>,
    width: usize,
    alive: AtomicBool,
    hole: Mutex<Option<std::ops::Range<u64>>>,
    cancel_after_read: Mutex<Option<Cancellation>>,
    read_calls: AtomicUsize,
    partial_limit: AtomicUsize,
}
impl Mock {
    fn new(data: Vec<u8>) -> Arc<Self> {
        Arc::new(Self {
            data: Mutex::new(data),
            width: 8,
            alive: AtomicBool::new(true),
            hole: Mutex::new(None),
            cancel_after_read: Mutex::new(None),
            read_calls: AtomicUsize::new(0),
            partial_limit: AtomicUsize::new(usize::MAX),
        })
    }
}
impl MemoryAccess for Mock {
    fn pid(&self) -> u32 {
        1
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
    fn regions(&self) -> Result<Vec<MemoryRegion>> {
        Ok(vec![MemoryRegion {
            base: 0x1000,
            size: self.data.lock().unwrap().len() as u64,
            readable: true,
            writable: true,
            executable: false,
            kind: RegionKind::Private,
        }])
    }
    fn read_into(&self, address: u64, buffer: &mut [u8]) -> Result<usize> {
        self.read_calls.fetch_add(1, Ordering::Relaxed);
        if !self.is_alive() {
            return Err(Error::ProcessExited);
        }
        let data = self.data.lock().unwrap();
        let offset = address
            .checked_sub(0x1000)
            .ok_or_else(|| invalid("out of range"))? as usize;
        let end = offset
            .checked_add(buffer.len())
            .ok_or_else(|| invalid("overflow"))?;
        if end > data.len() {
            return Err(Error::Memory {
                operation: "read",
                address,
                code: 299,
                transferred: 0,
            });
        }
        if let Some(hole) = self.hole.lock().unwrap().as_ref()
            && address < hole.end
            && address + buffer.len() as u64 > hole.start
        {
            return Err(Error::Memory {
                operation: "read",
                address,
                code: 299,
                transferred: 0,
            });
        }
        let count = buffer.len().min(self.partial_limit.load(Ordering::Relaxed));
        buffer[..count].copy_from_slice(&data[offset..offset + count]);
        if let Some(cancel) = self.cancel_after_read.lock().unwrap().as_ref() {
            cancel.cancel();
        }
        if count < buffer.len() {
            Err(Error::Memory {
                operation: "read",
                address,
                code: 299,
                transferred: count,
            })
        } else {
            Ok(count)
        }
    }
    fn write(&self, address: u64, bytes: &[u8]) -> Result<usize> {
        let offset = (address - 0x1000) as usize;
        let mut data = self.data.lock().unwrap();
        if offset + bytes.len() > data.len() {
            return Err(invalid("out of range"));
        }
        data[offset..offset + bytes.len()].copy_from_slice(bytes);
        Ok(bytes.len())
    }
}
fn options(root: &std::path::Path, workers: usize) -> ScanOptions {
    ScanOptions {
        chunk_size: 128,
        workers,
        snapshot_root: root.into(),
        ..ScanOptions::default()
    }
}

#[test]
fn scalar_and_parallel_scans_match_independent_oracle() {
    let mut state = 123_u32;
    let values: Vec<u32> = (0..8192)
        .map(|_| {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            state % 17
        })
        .collect();
    let memory = Mock::new(values.iter().flat_map(|v| v.to_le_bytes()).collect());
    let expected: Vec<u64> = values
        .iter()
        .enumerate()
        .filter(|(_, v)| **v == 7)
        .map(|(i, _)| 0x1000 + (i * 4) as u64)
        .collect();
    for workers in [1, 4] {
        let root = tempfile::tempdir().unwrap();
        let mut scan = ScanSession::new(
            memory.clone(),
            ValueType::U32,
            options(root.path(), workers),
        );
        let stats = scan
            .first(ScanQuery::exact("7"), &Cancellation::default())
            .unwrap();
        assert!(stats.complete);
        assert_eq!(stats.matches, expected.len() as u64);
        assert_eq!(
            scan.page(0, 10000)
                .unwrap()
                .iter()
                .map(|r| r.address)
                .collect::<Vec<_>>(),
            expected
        );
        assert_eq!(
            scan.page(3, 5)
                .unwrap()
                .iter()
                .map(|r| r.address)
                .collect::<Vec<_>>(),
            expected[3..8]
        );
    }
}
#[test]
fn all_numeric_types_boundaries_and_float_semantics() {
    for (ty, text) in [
        (ValueType::I8, "-128"),
        (ValueType::U8, "255"),
        (ValueType::I16, "-32768"),
        (ValueType::U16, "65535"),
        (ValueType::I32, "-2147483648"),
        (ValueType::U32, "4294967295"),
        (ValueType::I64, "-9223372036854775808"),
        (ValueType::U64, "18446744073709551615"),
        (ValueType::F32, "1.25"),
        (ValueType::F64, "-0.5"),
    ] {
        let bytes = ty.encode(text).unwrap();
        let mut data = vec![0; 4096];
        data[128..128 + bytes.len()].copy_from_slice(&bytes);
        let root = tempfile::tempdir().unwrap();
        let mut scan = ScanSession::new(Mock::new(data), ty, options(root.path(), 2));
        assert_eq!(
            scan.first(ScanQuery::exact(text), &Cancellation::default())
                .unwrap()
                .matches,
            1
        );
        assert_eq!(scan.page(0, 1).unwrap()[0].address, 0x1080);
    }
    let data = [f64::NAN, -0.0, 0.0, f64::INFINITY, 1.01]
        .iter()
        .flat_map(|v| v.to_le_bytes())
        .collect();
    let root = tempfile::tempdir().unwrap();
    let mut scan = ScanSession::new(Mock::new(data), ValueType::F64, options(root.path(), 1));
    assert_eq!(
        scan.first(ScanQuery::exact("0"), &Cancellation::default())
            .unwrap()
            .matches,
        2
    );
    assert_eq!(
        scan.first(ScanQuery::exact("NaN"), &Cancellation::default())
            .unwrap()
            .matches,
        0
    );
    let mut query = ScanQuery::exact("1");
    query.epsilon = 0.02;
    assert_eq!(
        scan.first(query, &Cancellation::default()).unwrap().matches,
        1
    );
}
#[test]
fn unknown_rescans_are_relative_to_last_successful_generation() {
    let memory = Mock::new(
        [10_i32, 20, 30, 40]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect(),
    );
    let root = tempfile::tempdir().unwrap();
    let mut scan = ScanSession::new(memory.clone(), ValueType::I32, options(root.path(), 4));
    let cancel = Cancellation::default();
    assert_eq!(
        scan.first(ScanQuery::mode(ScanMode::Unknown), &cancel)
            .unwrap()
            .matches,
        4
    );
    memory.write(0x1000, &11_i32.to_le_bytes()).unwrap();
    memory.write(0x1008, &29_i32.to_le_bytes()).unwrap();
    assert_eq!(
        scan.next(ScanQuery::mode(ScanMode::Changed), &cancel)
            .unwrap()
            .matches,
        2
    );
    memory.write(0x1000, &12_i32.to_le_bytes()).unwrap();
    assert_eq!(
        scan.next(ScanQuery::mode(ScanMode::Increased), &cancel)
            .unwrap()
            .matches,
        1
    );
    let cancelled = Cancellation::default();
    cancelled.cancel();
    assert!(matches!(
        scan.next(ScanQuery::mode(ScanMode::Unchanged), &cancelled),
        Err(Error::Cancelled)
    ));
    assert_eq!(scan.page(0, 10).unwrap()[0].value, "12");
    let file = root.path().join("not-a-directory");
    std::fs::write(&file, "x").unwrap();
    scan.options.snapshot_root = file;
    assert!(
        scan.next(ScanQuery::mode(ScanMode::Unchanged), &cancel)
            .is_err()
    );
    assert_eq!(scan.page(0, 10).unwrap()[0].value, "12");
}
#[test]
fn cross_block_unaligned_strings_and_wildcards() {
    for (ty, text, bytes) in [
        (ValueType::Utf8, "Rust中文", "Rust中文".as_bytes().to_vec()),
        (
            ValueType::Utf16,
            "Rust中文",
            ValueType::Utf16.encode("Rust中文").unwrap(),
        ),
        (
            ValueType::Bytes,
            "DE A? ?? EF",
            vec![0xde, 0xad, 0xb7, 0xef],
        ),
    ] {
        let mut data = vec![0; 1024];
        data[127..127 + bytes.len()].copy_from_slice(&bytes);
        let root = tempfile::tempdir().unwrap();
        let memory = Mock::new(data);
        let mut scan = ScanSession::new(memory.clone(), ty, options(root.path(), 4));
        assert_eq!(
            scan.first(ScanQuery::exact(text), &Cancellation::default())
                .unwrap()
                .matches,
            1
        );
        assert_eq!(scan.page(0, 1).unwrap()[0].address, 0x107f);
        assert_eq!(scan.stats().unwrap().snapshot_bytes, 8 + bytes.len() as u64);
        assert_eq!(
            scan.next(ScanQuery::exact(text), &Cancellation::default())
                .unwrap()
                .matches,
            1
        );
        assert_eq!(scan.page(0, 1).unwrap()[0].value, ty.format(&bytes));
        memory.write(0x107f, &[0]).unwrap();
        assert_eq!(
            scan.next(ScanQuery::exact(text), &Cancellation::default())
                .unwrap()
                .matches,
            0
        );
    }
}
#[test]
fn holes_are_reported_and_never_match_zero_filled_buffers() {
    let memory = Mock::new(vec![0; 12288]);
    *memory.hole.lock().unwrap() = Some(0x2000..0x3000);
    let root = tempfile::tempdir().unwrap();
    let mut opts = options(root.path(), 1);
    opts.chunk_size = 12288;
    let mut scan = ScanSession::new(memory.clone(), ValueType::U8, opts);
    let stats = scan
        .first(ScanQuery::exact("0"), &Cancellation::default())
        .unwrap();
    assert!(!stats.complete);
    assert_eq!(stats.unreadable_bytes, 4096);
    assert_eq!(stats.matches, 8192);
    *memory.hole.lock().unwrap() = None;
    let next = scan
        .next(ScanQuery::exact("0"), &Cancellation::default())
        .unwrap();
    assert!(!next.complete);
    assert_eq!(next.unreadable_bytes, 0);
    assert_eq!(next.matches, 8192);
}

#[test]
fn cancellation_during_collection_preserves_completed_results() {
    let memory = Mock::new(vec![7; 4096]);
    let root = tempfile::tempdir().unwrap();
    let mut scan = ScanSession::new(memory.clone(), ValueType::U8, options(root.path(), 2));
    let cancel = Cancellation::default();
    scan.first(ScanQuery::exact("7"), &cancel).unwrap();
    *memory.cancel_after_read.lock().unwrap() = Some(cancel.clone());
    assert!(matches!(
        scan.next(ScanQuery::mode(ScanMode::Unchanged), &cancel),
        Err(Error::Cancelled)
    ));
    assert_eq!(scan.stats().unwrap().matches, 4096);
    assert_eq!(scan.page(0, 1).unwrap()[0].value, "7");
}

#[test]
fn sparse_snapshots_preserve_paging_and_consecutive_comparisons() {
    for workers in [1, 4] {
        let mut data = vec![0; 256 * 1024];
        let offsets = [16, 65540, 131080];
        for offset in offsets {
            data[offset..offset + 4].copy_from_slice(&100_f32.to_le_bytes());
        }
        let memory = Mock::new(data);
        let root = tempfile::tempdir().unwrap();
        let mut opts = options(root.path(), workers);
        opts.chunk_size = 64 * 1024;
        let mut scan = ScanSession::new(memory.clone(), ValueType::F32, opts);
        let cancel = Cancellation::default();
        let first = scan.first(ScanQuery::exact("100"), &cancel).unwrap();
        assert!(first.complete);
        assert_eq!(first.matches, 3);
        assert_eq!(first.snapshot_bytes, 36);
        assert!(scan.page(0, 0).unwrap().is_empty());
        assert_eq!(
            scan.page(1, 1).unwrap()[0].address,
            0x1000 + offsets[1] as u64
        );
        assert!(scan.page(3, 10).unwrap().is_empty());
        for (offset, value) in offsets.into_iter().zip([101_f32, 102.0, 99.0]) {
            memory
                .write(0x1000 + offset as u64, &value.to_le_bytes())
                .unwrap();
        }
        // New matches outside the previous candidates must not enter a rescan.
        memory
            .write(0x1000 + 196608, &100_f32.to_le_bytes())
            .unwrap();
        let next = scan
            .next(ScanQuery::mode(ScanMode::Increased), &cancel)
            .unwrap();
        assert_eq!(next.matches, 2);
        assert_eq!(next.snapshot_bytes, 24);
        assert_eq!(next.peak_snapshot_bytes, 60);
        assert_eq!(
            scan.page(0, 10)
                .unwrap()
                .iter()
                .map(|r| r.value.as_str())
                .collect::<Vec<_>>(),
            ["101", "102"]
        );
        assert_eq!(
            scan.next(ScanQuery::mode(ScanMode::Unchanged), &cancel)
                .unwrap()
                .matches,
            2
        );
        let before = scan.page(0, 10).unwrap();
        *memory.cancel_after_read.lock().unwrap() = Some(cancel.clone());
        assert!(matches!(
            scan.next(ScanQuery::mode(ScanMode::Unchanged), &cancel),
            Err(Error::Cancelled)
        ));
        assert_eq!(scan.page(0, 10).unwrap()[0].value, before[0].value);
        *memory.cancel_after_read.lock().unwrap() = None;
        cancel.reset();
        let blocked = root.path().join("not-a-directory");
        std::fs::write(&blocked, b"x").unwrap();
        scan.options.snapshot_root = blocked;
        assert!(
            scan.next(ScanQuery::mode(ScanMode::Unchanged), &cancel)
                .is_err()
        );
        assert_eq!(scan.stats().unwrap().snapshot_bytes, 24);
        assert_eq!(scan.page(0, 10).unwrap()[1].value, "102");
    }
}

#[test]
fn dense_snapshots_shrink_to_sparse_and_empty_without_losing_history() {
    let memory = Mock::new(vec![0; 32768]);
    let root = tempfile::tempdir().unwrap();
    let mut opts = options(root.path(), 2);
    opts.chunk_size = 4096;
    let mut scan = ScanSession::new(memory.clone(), ValueType::I32, opts);
    let cancel = Cancellation::default();
    let first = scan
        .first(ScanQuery::mode(ScanMode::Unknown), &cancel)
        .unwrap();
    assert_eq!(first.matches, 8192);
    assert!(first.snapshot_bytes > 32768);
    memory.write(0x1000 + 16384, &10_i32.to_le_bytes()).unwrap();
    let next = scan
        .next(ScanQuery::mode(ScanMode::Changed), &cancel)
        .unwrap();
    assert_eq!(next.matches, 1);
    assert_eq!(next.snapshot_bytes, 12);
    memory.write(0x1000 + 16384, &11_i32.to_le_bytes()).unwrap();
    assert_eq!(
        scan.next(ScanQuery::mode(ScanMode::Increased), &cancel)
            .unwrap()
            .matches,
        1
    );
    assert_eq!(scan.page(0, 1).unwrap()[0].value, "11");
    let empty = scan
        .next(ScanQuery::mode(ScanMode::Decreased), &cancel)
        .unwrap();
    assert_eq!(empty.matches, 0);
    assert_eq!(empty.snapshot_bytes, 0);
    let reads = memory.read_calls.load(Ordering::Relaxed);
    assert_eq!(
        scan.next(ScanQuery::exact("0"), &cancel).unwrap().matches,
        0
    );
    assert_eq!(memory.read_calls.load(Ordering::Relaxed), reads);
    assert!(scan.page(0, 10).unwrap().is_empty());
    memory.alive.store(false, Ordering::Relaxed);
    assert!(matches!(
        scan.next(ScanQuery::exact("0"), &cancel),
        Err(Error::ProcessExited)
    ));
}

#[test]
fn packed_snapshots_preserve_mixed_blocks_and_flush_before_publication() {
    let mut values = vec![0_u32; 64 * 32];
    for (block, values) in values.chunks_mut(32).enumerate() {
        match block % 3 {
            0 => values.fill(7),
            1 => values[31] = 7,
            _ => {}
        }
    }
    let expected: Vec<u64> = values
        .iter()
        .enumerate()
        .filter(|(_, v)| **v == 7)
        .map(|(i, _)| 0x1000 + (i * 4) as u64)
        .collect();
    for workers in [1, 4] {
        let root = tempfile::tempdir().unwrap();
        let memory = Mock::new(values.iter().flat_map(|v| v.to_le_bytes()).collect());
        let mut scan = ScanSession::new(
            memory.clone(),
            ValueType::U32,
            options(root.path(), workers),
        );
        let cancel = Cancellation::default();
        scan.first(ScanQuery::exact("7"), &cancel).unwrap();
        assert_eq!(
            scan.page(0, 10000)
                .unwrap()
                .iter()
                .map(|r| r.address)
                .collect::<Vec<_>>(),
            expected
        );
        assert_eq!(
            scan.page(29, 12)
                .unwrap()
                .iter()
                .map(|r| r.address)
                .collect::<Vec<_>>(),
            expected[29..41]
        );
        let changed: Vec<u64> = expected.iter().copied().step_by(2).collect();
        for address in &changed {
            memory.write(*address, &8_u32.to_le_bytes()).unwrap();
        }
        scan.next(ScanQuery::mode(ScanMode::Changed), &cancel)
            .unwrap();
        let page = scan.page(0, 10000).unwrap();
        assert_eq!(page.iter().map(|r| r.address).collect::<Vec<_>>(), changed);
        assert!(page.iter().all(|r| r.value == "8"));

        let generations: Vec<_> = std::fs::read_dir(root.path())
            .unwrap()
            .map(|e| e.unwrap())
            .collect();
        assert_eq!(generations.len(), 1);
        let files: Vec<_> = std::fs::read_dir(generations[0].path())
            .unwrap()
            .map(|e| e.unwrap().metadata().unwrap())
            .collect();
        assert!(!files.is_empty());
        assert!(files.len() <= workers);
        assert_eq!(
            files.iter().map(|f| f.len()).sum::<u64>(),
            scan.stats().unwrap().snapshot_bytes
        );
    }
}

#[test]
fn sparse_float_values_preserve_signed_zero_and_epsilon_matches() {
    let mut data: Vec<u8> = [f32::NAN; 1024]
        .iter()
        .flat_map(|v| v.to_le_bytes())
        .collect();
    data[4..8].copy_from_slice(&(-0.0_f32).to_le_bytes());
    data[12..16].copy_from_slice(&0.0_f32.to_le_bytes());
    data[20..24].copy_from_slice(&1.01_f32.to_le_bytes());
    let memory = Mock::new(data);
    let root = tempfile::tempdir().unwrap();
    let mut opts = options(root.path(), 1);
    opts.chunk_size = 4096;
    let mut scan = ScanSession::new(memory.clone(), ValueType::F32, opts);
    let cancel = Cancellation::default();
    assert_eq!(
        scan.first(ScanQuery::exact("0"), &cancel)
            .unwrap()
            .snapshot_bytes,
        24
    );
    memory.write(0x1004, &0_f32.to_le_bytes()).unwrap();
    assert_eq!(
        scan.next(ScanQuery::mode(ScanMode::Changed), &cancel)
            .unwrap()
            .matches,
        1
    );
    assert_eq!(scan.page(0, 1).unwrap()[0].address, 0x1004);
    let mut approximate = ScanQuery::exact("1");
    approximate.epsilon = 0.02;
    assert_eq!(scan.first(approximate, &cancel).unwrap().matches, 1);
    assert_eq!(
        scan.next(ScanQuery::mode(ScanMode::Unchanged), &cancel)
            .unwrap()
            .matches,
        1
    );
    assert_eq!(scan.page(0, 1).unwrap()[0].value, "1.01");
}

#[test]
fn sparse_cross_block_values_use_absolute_alignment() {
    let mut data = vec![0; 511];
    for offset in [2, 128, 254, 380] {
        data[offset..offset + 4].copy_from_slice(&100_f32.to_le_bytes());
    }
    let expected: Vec<u64> = data
        .windows(4)
        .enumerate()
        .filter(|(i, v)| (0x1000 + *i) % 3 == 0 && *v == 100_f32.to_le_bytes())
        .map(|(i, _)| 0x1000 + i as u64)
        .collect();
    for workers in [1, 4] {
        let root = tempfile::tempdir().unwrap();
        let mut opts = options(root.path(), workers);
        opts.chunk_size = 127;
        opts.start = 0x1001;
        opts.alignment = Some(3);
        let memory = Mock::new(data.clone());
        let mut scan = ScanSession::new(memory.clone(), ValueType::F32, opts);
        let cancel = Cancellation::default();
        assert_eq!(
            scan.first(ScanQuery::exact("100"), &cancel)
                .unwrap()
                .matches,
            expected.len() as u64
        );
        assert_eq!(
            scan.page(0, 10)
                .unwrap()
                .iter()
                .map(|r| r.address)
                .collect::<Vec<_>>(),
            expected
        );
        memory.write(expected[1], &101_f32.to_le_bytes()).unwrap();
        assert_eq!(
            scan.next(ScanQuery::mode(ScanMode::Changed), &cancel)
                .unwrap()
                .matches,
            1
        );
        assert_eq!(scan.page(0, 1).unwrap()[0].address, expected[1]);
    }
}

#[test]
fn reused_read_buffers_never_turn_unreadable_bytes_into_matches() {
    let memory = Mock::new(vec![7; 16384]);
    *memory.hole.lock().unwrap() = Some(0x3000..0x5000);
    let root = tempfile::tempdir().unwrap();
    let mut opts = options(root.path(), 1);
    opts.chunk_size = 8192;
    let mut scan = ScanSession::new(memory.clone(), ValueType::U8, opts);
    let first = scan
        .first(ScanQuery::exact("7"), &Cancellation::default())
        .unwrap();
    assert_eq!(first.matches, 8192);
    assert_eq!(first.unreadable_bytes, 8192);
    assert!(!first.complete);
    assert_eq!(scan.page(8191, 2).unwrap().len(), 1);
}

#[test]
fn partial_page_transfers_only_publish_valid_sparse_candidates() {
    let mut data = vec![0; 8192];
    for offset in [0, 2048, 4096, 6144] {
        data[offset..offset + 4].copy_from_slice(&100_f32.to_le_bytes());
    }
    let memory = Mock::new(data);
    memory.partial_limit.store(1024, Ordering::Relaxed);
    let root = tempfile::tempdir().unwrap();
    let mut opts = options(root.path(), 1);
    opts.chunk_size = 8192;
    let mut scan = ScanSession::new(memory.clone(), ValueType::F32, opts);
    let cancel = Cancellation::default();
    let first = scan.first(ScanQuery::exact("100"), &cancel).unwrap();
    assert_eq!(first.matches, 2);
    assert_eq!(first.unreadable_bytes, 6144);
    assert_eq!(first.snapshot_bytes, 24);
    assert_eq!(
        scan.page(0, 10)
            .unwrap()
            .iter()
            .map(|r| r.address)
            .collect::<Vec<_>>(),
        [0x1000, 0x2000]
    );
    memory.partial_limit.store(usize::MAX, Ordering::Relaxed);
    let next = scan
        .next(ScanQuery::mode(ScanMode::Unchanged), &cancel)
        .unwrap();
    assert_eq!(next.matches, 2);
    assert_eq!(next.unreadable_bytes, 0);
    assert!(!next.complete);
}

#[test]
fn removing_a_group_stops_all_descendant_freezes() {
    let context = ScriptContext::new(Mock::new(vec![1; 4096]));
    let (parent, child) = {
        let mut table = context.table.lock().unwrap();
        let parent = table.add("Group", ValueType::U8, "1000", None).unwrap();
        table.set(parent, "group", "true").unwrap();
        let child = table
            .add("Child", ValueType::U8, "1001", Some(parent))
            .unwrap();
        (parent, child)
    };
    context.set_active(child, true).unwrap();
    assert!(context.freezes.active(child));
    context.remove_record(parent).unwrap();
    assert!(context.freezes.statuses().is_empty());
    assert!(context.table.lock().unwrap().records().unwrap().is_empty());
}
#[test]
fn range_rescan_and_unaligned_numeric() {
    let memory = Mock::new(
        [1_i32, 2, 3, 4, 5]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect(),
    );
    let root = tempfile::tempdir().unwrap();
    let mut scan = ScanSession::new(memory.clone(), ValueType::I32, options(root.path(), 2));
    assert_eq!(
        scan.first(
            ScanQuery {
                mode: ScanMode::Range,
                value: "2".into(),
                upper: Some("4".into()),
                epsilon: 0.0
            },
            &Cancellation::default()
        )
        .unwrap()
        .matches,
        3
    );
    memory.write(0x1004, &1_i32.to_le_bytes()).unwrap();
    assert_eq!(
        scan.next(
            ScanQuery::mode(ScanMode::Decreased),
            &Cancellation::default()
        )
        .unwrap()
        .matches,
        1
    );
    let mut data = vec![0; 512];
    data[127..131].copy_from_slice(&123456_u32.to_le_bytes());
    let mut opts = options(root.path(), 2);
    opts.alignment = Some(1);
    let mut scan = ScanSession::new(Mock::new(data), ValueType::U32, opts);
    assert_eq!(
        scan.first(ScanQuery::exact("123456"), &Cancellation::default())
            .unwrap()
            .matches,
        1
    );
}
#[test]
fn pointer_order_and_shared_freeze_scheduler() {
    let mut data = vec![0; 4096];
    data[..8].copy_from_slice(&0x1100_u64.to_le_bytes());
    data[0x110..0x118].copy_from_slice(&0x1200_u64.to_le_bytes());
    let memory = Mock::new(data);
    let symbols = Symbols::default();
    let expression = AddressExpr {
        base: "fixture.exe".into(),
        offsets: vec![0x20, 0x10],
    };
    assert_eq!(expression.resolve(&*memory, &symbols).unwrap(), 0x1220);
    let freezes = FreezeService::new(memory.clone(), symbols);
    freezes
        .set(
            1,
            expression,
            99_u32.to_le_bytes().to_vec(),
            Duration::from_millis(5),
        )
        .unwrap();
    for _ in 0..100 {
        let mut bytes = [0; 4];
        memory.read_into(0x1220, &mut bytes).unwrap();
        if u32::from_le_bytes(bytes) == 99 {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let mut bytes = [0; 4];
    memory.read_into(0x1220, &mut bytes).unwrap();
    assert_eq!(u32::from_le_bytes(bytes), 99);
    freezes.shutdown();
    assert!(freezes.statuses().is_empty());
}
#[test]
fn ct_preserves_unknown_nodes_and_rejects_assembly() {
    let xml = r#"<CheatTable CheatEngineTableVersion="45"><Custom><Keep attr="yes">payload</Keep></Custom><LuaScript>answer=42</LuaScript><CheatEntries><CheatEntry><ID>1</ID><Description>"Group"</Description><GroupHeader>1</GroupHeader><CheatEntries><CheatEntry><ID>2</ID><Description>"Pointer"</Description><VariableType>4 Bytes</VariableType><Address>fixture.exe</Address><Offsets><Offset>20</Offset><Offset>10</Offset></Offsets><Unknown>stay</Unknown></CheatEntry><CheatEntry><ID>3</ID><VariableType>Auto Assembler Script</VariableType><AssemblerScript>[ENABLE]
alloc(foo,64)
[DISABLE]
dealloc(foo)</AssemblerScript></CheatEntry></CheatEntries></CheatEntry></CheatEntries></CheatTable>"#;
    let mut table = CheatTable::parse(xml).unwrap();
    assert_eq!(table.record(2).unwrap().parent, Some(1));
    assert_eq!(table.record(2).unwrap().address.offsets, vec![0x20, 0x10]);
    assert!(table.record(3).unwrap().unsupported.is_some());
    table.set(2, "description", "Edited").unwrap();
    let output = table.to_xml().unwrap();
    assert!(output.contains("<Unknown>stay</Unknown>"));
    assert!(output.contains("attr=\"yes\""));
    let restored = CheatTable::parse(&output).unwrap();
    assert_eq!(restored.record(2).unwrap().description, "Edited");
    assert_eq!(restored.lua_script(), "answer=42");
    assert!(lua_sections("[ENABLE]\n{$lua}\nif syntaxcheck then return end\nwriteInteger(123,1)\n[DISABLE]\n{$lua}\nwriteInteger(123,0)").is_ok());
}

#[test]
fn ct_byte_lengths_ignore_preserved_unicode_metadata() {
    let mut table = CheatTable::default();
    let id = table.add("Value", ValueType::Utf16, "1000", None).unwrap();
    table.set(id, "length", "3").unwrap();
    assert_eq!(table.record(id).unwrap().length, 6);

    table.set(id, "type", "bytes").unwrap();
    let record = table.record(id).unwrap();
    assert_eq!(record.value_type, Some(ValueType::Bytes));
    assert_eq!(record.length, 1);
    table.set(id, "length", "3").unwrap();

    let xml = table.to_xml().unwrap();
    assert!(xml.contains("<Unicode>1</Unicode>"));
    let restored = CheatTable::parse(&xml).unwrap();
    assert_eq!(restored.record(id).unwrap().length, 3);

    table.set(id, "type", "utf8").unwrap();
    table.set(id, "length", "3").unwrap();
    assert_eq!(table.record(id).unwrap().length, 3);
    table.set(id, "type", "utf16").unwrap();
    table.set(id, "length", "3").unwrap();
    assert_eq!(table.record(id).unwrap().length, 6);
}

#[test]
fn ct_converted_byte_record_respects_read_write_and_freeze_bounds() {
    let memory = Mock::new(vec![0xAA, 0xBB]);
    let context = ScriptContext::new(memory.clone());
    let id = {
        let mut table = context.table.lock().unwrap();
        let id = table.add("Value", ValueType::Utf16, "1000", None).unwrap();
        table.set(id, "type", "bytes").unwrap();
        id
    };

    assert!(
        context
            .write_record(id, "11 22", true)
            .unwrap_err()
            .to_string()
            .contains("value exceeds record length")
    );
    assert_eq!(*memory.data.lock().unwrap(), [0xAA, 0xBB]);
    assert_eq!(context.write_record(id, "11", true).unwrap(), 1);
    assert_eq!(*memory.data.lock().unwrap(), [0x11, 0xBB]);

    // Activation must not read the adjacent byte, even if it is unreadable.
    *memory.hole.lock().unwrap() = Some(0x1001..0x1002);
    context.set_active(id, true).unwrap();
    assert!(context.freezes.active(id));
    memory.write(0x1000, &[0x99, 0xCC]).unwrap();
    for _ in 0..200 {
        if memory.data.lock().unwrap()[0] == 0x11 {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    context.freezes.shutdown();
    assert_eq!(*memory.data.lock().unwrap(), [0x11, 0xCC]);
}
