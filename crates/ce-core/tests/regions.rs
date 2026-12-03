use ce_core::*;
use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};

fn region(
    base: u64,
    size: u64,
    state: u32,
    protect: u32,
    kind: u32,
    allocation: u64,
) -> MemoryRegion {
    MemoryRegion::from_win32(
        base,
        size,
        Win32RegionMetadata {
            state,
            protect,
            r#type: kind,
            allocation_base: allocation,
            allocation_protect: 4,
            valid_fields: 0,
        },
    )
}
struct Memory {
    rows: Vec<MemoryRegion>,
    calls: Mutex<Vec<u64>>,
    fail: Option<u64>,
    cancel: Option<Cancellation>,
    exit_at: Option<u64>,
    alive: AtomicBool,
    width: usize,
    unsupported: bool,
}
impl Memory {
    fn new() -> Self {
        Self {
            rows: vec![
                region(0, 0x1000, 0x10000, 0xdead, 0xdead, u64::MAX),
                region(0x1000, 0x2000, 0x1000, 4, 0x20000, 0x1000),
                region(0x3000, 0x1000, 0x1000, 0x104, 0x20000, 0x1000),
                region(0x4000, 0x1000, 0x2000, 0xdead, 0x20000, 0x1000),
                region(0x5000, 0x4000, 0x10000, 0xbeef, 0xbeef, u64::MAX),
            ],
            calls: Mutex::default(),
            fail: None,
            cancel: None,
            exit_at: None,
            alive: AtomicBool::new(true),
            width: 8,
            unsupported: false,
        }
    }
}
impl MemoryAccess for Memory {
    fn pid(&self) -> u32 {
        1
    }
    fn pointer_width(&self) -> usize {
        self.width
    }
    fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Relaxed)
    }
    fn regions(&self) -> Result<Vec<MemoryRegion>> {
        Ok(self.rows.clone())
    }
    fn modules(&self) -> Result<Vec<ModuleInfo>> {
        Ok(Vec::new())
    }
    fn read_into(&self, _: u64, _: &mut [u8]) -> Result<usize> {
        panic!("metadata query must not read bytes")
    }
    fn write(&self, _: u64, _: &[u8]) -> Result<usize> {
        panic!("metadata query must not write")
    }
    fn query_region(&self, address: u64) -> Result<MemoryRegion> {
        self.calls.lock().unwrap().push(address);
        if self.unsupported {
            return Err(Error::Unsupported("mock query".into()));
        }
        if let Some(cancel) = &self.cancel {
            cancel.cancel();
        }
        if self.exit_at == Some(address) {
            self.alive.store(false, Ordering::Relaxed);
        }
        if self.fail == Some(address) {
            return Err(Error::Memory {
                operation: "query",
                address,
                code: 5,
                transferred: 0,
            });
        }
        self.rows
            .iter()
            .find(|r| {
                r.base == address || r.base <= address && address < r.base.saturating_add(r.size)
            })
            .cloned()
            .ok_or_else(|| invalid("outside mock address space"))
    }
}
fn range(start: u64, end: u64) -> RegionRange {
    RegionRange { start, end }
}

#[test]
fn original_fields_and_validity_survive_serialization() {
    let memory = Memory::new();
    for row in &memory.rows {
        let restored: MemoryRegion =
            serde_json::from_value(serde_json::to_value(row).unwrap()).unwrap();
        assert_eq!(restored.win32, row.win32);
        validate_region(&restored, 8).unwrap();
    }
    assert_eq!(memory.rows[0].win32.unwrap().valid_fields, 1);
    assert_eq!(memory.rows[1].win32.unwrap().valid_fields, 31);
    assert_eq!(memory.rows[2].win32.unwrap().protect, 0x104);
    assert!(!memory.rows[2].readable);
    assert_eq!(memory.rows[3].win32.unwrap().valid_fields, 29);
    assert_eq!(memory.rows[3].copy_on_write, None);
    assert_eq!(memory.rows[4].kind, RegionKind::Unknown);
    let mut raw = memory.rows[1].win32.unwrap();
    raw.allocation_protect = 0;
    raw.r#type = 0x12345;
    raw.protect = 0x280;
    let cow = MemoryRegion::from_win32(0x1000, 4096, raw);
    assert_eq!(cow.win32.unwrap().valid_fields, 15);
    assert_eq!(cow.copy_on_write, Some(true));
    assert_eq!(cow.kind, RegionKind::Unknown);
    raw.state = 0x80000000;
    assert_eq!(
        MemoryRegion::from_win32(0, 4096, raw)
            .win32
            .unwrap()
            .valid_fields,
        1
    );
}

#[test]
fn interior_overlapping_and_cross_region_windows_retain_full_bounds() {
    let memory = Memory::new();
    let ranges = vec![
        range(0x5100, 0x5200),
        range(0x1800, 0x1900),
        range(0x2ff8, 0x5010),
        range(0x1800, 0x1900),
    ];
    let result = query_regions(&memory, ranges.clone(), &Cancellation::default()).unwrap();
    assert!(result.complete);
    assert_eq!(
        result
            .regions
            .iter()
            .map(|r| (r.base, r.size))
            .collect::<Vec<_>>(),
        vec![
            (0x1000, 0x2000),
            (0x3000, 0x1000),
            (0x4000, 0x1000),
            (0x5000, 0x4000)
        ]
    );
    assert_eq!(
        *memory.calls.lock().unwrap(),
        vec![0, 0x1000, 0x3000, 0x4000, 0x5000]
    );
    let mut ranges = ranges;
    ranges.sort_by_key(|r| r.start);
    validate_region_coverage(
        &result.regions,
        &result.query,
        ranges.into_iter().map(Ok),
        8,
    )
    .unwrap();
    let exact = query_regions(
        &Memory::new(),
        vec![range(0x3000, 0x4000)],
        &Cancellation::default(),
    )
    .unwrap();
    assert_eq!(exact.regions.len(), 1);
    assert_eq!(exact.regions[0].base, 0x3000);
}

#[test]
fn failure_retains_observations_and_marks_only_selected_suffixes() {
    let mut memory = Memory::new();
    memory.fail = Some(0x3000);
    let ranges = vec![
        range(0x2ff0, 0x3100),
        range(0x3050, 0x3200),
        range(0x5200, 0x5300),
    ];
    let result = query_regions(&memory, ranges.clone(), &Cancellation::default()).unwrap();
    assert!(!result.complete);
    assert_eq!(result.regions.len(), 1);
    assert_eq!(
        result
            .query
            .errors
            .iter()
            .map(|e| (e.start, e.end, e.win32_code))
            .collect::<Vec<_>>(),
        vec![(0x3000, 0x3200, Some(5)), (0x5200, 0x5300, Some(5))]
    );
    assert_eq!(*memory.calls.lock().unwrap(), vec![0, 0x1000, 0x3000]);
    validate_region_coverage(
        &result.regions,
        &result.query,
        ranges.iter().copied().map(Ok),
        8,
    )
    .unwrap();
    let mut corrupt = result.clone();
    corrupt.query.errors[0].end = 0x3201;
    assert!(
        validate_region_coverage(
            &corrupt.regions,
            &corrupt.query,
            ranges.iter().copied().map(Ok),
            8
        )
        .is_err()
    );
    corrupt = result;
    corrupt.regions[0].win32.as_mut().unwrap().valid_fields = 1;
    assert!(
        validate_region_coverage(
            &corrupt.regions,
            &corrupt.query,
            ranges.into_iter().map(Ok),
            8
        )
        .is_err()
    );
}

#[test]
fn adjacent_regions_from_distinct_allocations_stay_separate() {
    let mut memory = Memory::new();
    memory.rows[2] = region(0x3000, 0x1000, 0x1000, 4, 0x20000, 0x3000);
    let result = query_regions(
        &memory,
        vec![range(0x2ff0, 0x3010)],
        &Cancellation::default(),
    )
    .unwrap();
    assert!(result.complete);
    assert_eq!(result.regions.len(), 2);
    assert_eq!(result.regions[0].win32.unwrap().allocation_base, 0x1000);
    assert_eq!(result.regions[1].win32.unwrap().allocation_base, 0x3000);
    assert_eq!(result.regions[0].size, 0x2000);
    assert_eq!(result.regions[1].size, 0x1000);
}

#[test]
fn invalid_inputs_cancellation_and_exit_do_not_return_partial_success() {
    let memory = Memory::new();
    for ranges in [vec![range(2, 1)], vec![range(1, 1)]] {
        assert!(query_regions(&memory, ranges, &Cancellation::default()).is_err());
    }
    assert!(memory.calls.lock().unwrap().is_empty());
    assert!(
        query_regions(&memory, vec![], &Cancellation::default())
            .unwrap()
            .complete
    );
    let cancel = Cancellation::default();
    let mut memory = Memory::new();
    memory.cancel = Some(cancel.clone());
    assert!(matches!(
        query_regions(&memory, vec![range(0x1000, 0x2000)], &cancel),
        Err(Error::Cancelled)
    ));
    memory.alive.store(false, Ordering::Relaxed);
    assert!(matches!(
        query_regions(&memory, vec![], &Cancellation::default()),
        Err(Error::ProcessExited)
    ));
    let mut memory = Memory::new();
    memory.exit_at = Some(0x3000);
    assert!(matches!(
        query_regions(
            &memory,
            vec![range(0x2000, 0x4000)],
            &Cancellation::default()
        ),
        Err(Error::ProcessExited)
    ));
    assert_eq!(*memory.calls.lock().unwrap(), vec![0, 0x1000, 0x3000]);
}

#[test]
fn x86_top_boundary_is_inclusive_only_as_an_exclusive_end() {
    let mut memory = Memory::new();
    memory.width = 4;
    memory.rows = vec![
        region(0, (1_u64 << 32) - 4096, 0x10000, 0, 0, 0),
        region(
            (1_u64 << 32) - 4096,
            4096,
            0x1000,
            4,
            0x20000,
            (1_u64 << 32) - 4096,
        ),
    ];
    let result = query_regions(
        &memory,
        vec![range((1_u64 << 32) - 8, 1_u64 << 32)],
        &Cancellation::default(),
    )
    .unwrap();
    assert!(result.complete);
    assert_eq!(result.regions[0].size, 4096);
    assert!(
        query_regions(
            &memory,
            vec![range(1_u64 << 32, (1_u64 << 32) + 1)],
            &Cancellation::default()
        )
        .is_err()
    );
}

#[test]
fn malformed_query_results_are_gaps_instead_of_infinite_loops() {
    for size in [0, u64::MAX] {
        let mut memory = Memory::new();
        memory.rows[1].size = size;
        let result = query_regions(
            &memory,
            vec![range(0x1800, 0x1900)],
            &Cancellation::default(),
        )
        .unwrap();
        assert!(!result.complete);
    }
    let mut memory = Memory::new();
    memory.rows[1].base = 0x800;
    memory.rows[1].size = 0x2800;
    let result = query_regions(
        &memory,
        vec![range(0x1800, 0x1900)],
        &Cancellation::default(),
    )
    .unwrap();
    assert!(!result.complete);
    assert_eq!(result.query.errors[0].query_address, 0x1000);
}

#[test]
fn unsupported_queries_mark_all_requested_ranges_without_inventing_regions() {
    let mut memory = Memory::new();
    memory.unsupported = true;
    let ranges = vec![range(0x1100, 0x1200), range(0x5100, 0x5200)];
    let result = query_regions(&memory, ranges.clone(), &Cancellation::default()).unwrap();
    assert!(!result.complete);
    assert!(result.regions.is_empty());
    assert_eq!(result.query.errors.len(), 2);
    assert!(
        result
            .query
            .errors
            .iter()
            .all(|e| e.win32_code.is_none() && e.query_address == 0)
    );
    validate_region_coverage(
        &result.regions,
        &result.query,
        ranges.into_iter().map(Ok),
        8,
    )
    .unwrap();
}
