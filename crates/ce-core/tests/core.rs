use ce_core::*;
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

struct Mock {
    data: Mutex<Vec<u8>>,
    width: usize,
    alive: AtomicBool,
    hole: Mutex<Option<std::ops::Range<u64>>>,
    cancel_after_read: Mutex<Option<Cancellation>>,
}
impl Mock {
    fn new(data: Vec<u8>) -> Arc<Self> {
        Arc::new(Self {
            data: Mutex::new(data),
            width: 8,
            alive: AtomicBool::new(true),
            hole: Mutex::new(None),
            cancel_after_read: Mutex::new(None),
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
        buffer.copy_from_slice(&data[offset..end]);
        if let Some(cancel) = self.cancel_after_read.lock().unwrap().as_ref() {
            cancel.cancel();
        }
        Ok(buffer.len())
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
        let mut scan = ScanSession::new(Mock::new(data), ty, options(root.path(), 4));
        assert_eq!(
            scan.first(ScanQuery::exact(text), &Cancellation::default())
                .unwrap()
                .matches,
            1
        );
        assert_eq!(scan.page(0, 1).unwrap()[0].address, 0x107f);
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
