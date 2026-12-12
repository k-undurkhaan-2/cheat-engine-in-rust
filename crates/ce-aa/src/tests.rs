use super::*;
use ce_core::*;
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

#[derive(Default)]
pub(super) struct State {
    pub(super) data: BTreeMap<u64, Vec<u8>>,
    protection: BTreeMap<u64, PageProtection>,
    pub(super) allocations: Vec<u64>,
    pub(super) partial: bool,
    pub(super) release_fail: bool,
    pub(super) writes: usize,
    pub(super) events: Vec<(&'static str, u64)>,
    protects: usize,
    flushes: usize,
    flush_fail: bool,
    incomplete: bool,
    far: bool,
    next_allocation: usize,
    pub(super) mutate_source: bool,
    pub(super) creation_offset: u64,
}
pub(super) struct Memory {
    pub(super) state: Mutex<State>,
    width: usize,
    pub(super) alive: AtomicBool,
}
impl Memory {
    pub(super) fn new(width: usize) -> Arc<Self> {
        Arc::new(Self {
            width,
            alive: AtomicBool::new(true),
            state: Mutex::new(State {
                data: BTreeMap::from([(0x10000, vec![0x90; 8192])]),
                protection: BTreeMap::from([
                    (0x10000, PageProtection(0x20)),
                    (0x11000, PageProtection(0x20)),
                ]),
                ..Default::default()
            }),
        })
    }
    pub(super) fn bytes(&self, address: u64, length: usize) -> Vec<u8> {
        let mut bytes = vec![0; length];
        read_exact(self, address, &mut bytes).unwrap();
        bytes
    }
}
impl MemoryAccess for Memory {
    fn pid(&self) -> u32 {
        42
    }
    fn creation_time(&self) -> ce_core::Result<u64> {
        Ok(12345 + self.state.lock().unwrap().creation_offset)
    }
    fn pointer_width(&self) -> usize {
        self.width
    }
    fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Relaxed)
    }
    fn modules(&self) -> ce_core::Result<Vec<ModuleInfo>> {
        Ok(vec![ModuleInfo {
            name: "fixture.exe".into(),
            base: 0x10000,
            size: 8192,
        }])
    }
    fn regions(&self) -> ce_core::Result<Vec<MemoryRegion>> {
        Ok(self
            .state
            .lock()
            .unwrap()
            .data
            .iter()
            .map(|(&base, data)| MemoryRegion {
                base,
                size: data.len() as u64,
                readable: true,
                writable: true,
                executable: true,
                copy_on_write: None,
                kind: RegionKind::Private,
                win32: None,
            })
            .collect())
    }
    fn read_into(&self, address: u64, out: &mut [u8]) -> ce_core::Result<usize> {
        let mut state = self.state.lock().unwrap();
        if state.mutate_source && address == 0x10000 && out.len() > 1 {
            state.data.get_mut(&0x10000).unwrap()[0] = 0x90;
            state.mutate_source = false;
        }
        let (&base, data) = state
            .data
            .range(..=address)
            .next_back()
            .ok_or_else(|| invalid("mock read outside memory"))?;
        let start = (address - base) as usize;
        if start >= data.len() {
            return Ok(0);
        }
        let n = out.len().min(data.len() - start);
        let n = if state.incomplete { n / 2 } else { n };
        out[..n].copy_from_slice(&data[start..start + n]);
        Ok(n)
    }
    fn write(&self, address: u64, bytes: &[u8]) -> ce_core::Result<usize> {
        let mut state = self.state.lock().unwrap();
        state.writes += 1;
        state.events.push(("write", address));
        let n = if state.partial {
            state.partial = false;
            bytes.len() / 2
        } else {
            bytes.len()
        };
        let (&base, data) = state
            .data
            .range_mut(..=address)
            .next_back()
            .ok_or_else(|| invalid("mock write outside memory"))?;
        let start = (address - base) as usize;
        if start + n > data.len() {
            return Err(invalid("mock write outside block"));
        }
        data[start..start + n].copy_from_slice(&bytes[..n]);
        Ok(n)
    }
    fn allocate(
        &self,
        size: usize,
        near: Option<u64>,
        protection: PageProtection,
    ) -> ce_core::Result<u64> {
        let mut state = self.state.lock().unwrap();
        let base = if state.far {
            0x9000_0000
        } else {
            near.unwrap_or(0x10000) + 0x10000 + state.next_allocation as u64 * 0x10000
        } & !4095;
        state.allocations.push(base);
        state.next_allocation += 1;
        state.data.insert(base, vec![0; size.div_ceil(4096) * 4096]);
        for page in (0..size).step_by(4096) {
            state.protection.insert(base + page as u64, protection);
        }
        Ok(base)
    }
    fn release(&self, base: u64) -> ce_core::Result<()> {
        let mut state = self.state.lock().unwrap();
        if state.release_fail {
            return Err(invalid("mock release failure"));
        }
        state.events.push(("release", base));
        state.data.remove(&base);
        state.allocations.retain(|&a| a != base);
        Ok(())
    }
    fn protection(&self, address: u64) -> ce_core::Result<ProtectionRegion> {
        Ok(ProtectionRegion {
            base: address & !4095,
            size: 4096,
            protection: *self
                .state
                .lock()
                .unwrap()
                .protection
                .get(&(address & !4095))
                .ok_or_else(|| invalid("mock unmapped page"))?,
        })
    }
    fn protect(&self, address: u64, _: usize, protection: PageProtection) -> ce_core::Result<()> {
        let mut state = self.state.lock().unwrap();
        state.protects += 1;
        state.protection.insert(address, protection);
        Ok(())
    }
    fn flush_instructions(&self, address: u64, _: usize) -> ce_core::Result<()> {
        let mut state = self.state.lock().unwrap();
        state.flushes += 1;
        state.events.push(("flush", address));
        if state.flush_fail {
            return Err(invalid("mock instruction flush failure"));
        }
        Ok(())
    }
}
pub(super) fn engine(memory: &Arc<Memory>) -> Engine {
    Engine::new(memory.clone(), Symbols::default())
}
pub(super) fn enable(engine: &mut Engine, script: &str) -> ActivationHandle {
    engine
        .enable(
            script,
            &section(script, true).unwrap(),
            &Cancellation::default(),
        )
        .unwrap()
}

#[test]
fn code_cave_forward_labels_symbols_and_restore_both_architectures() {
    let script = "[ENABLE]\nassert(fixture.exe+10,90 90 90 90 90)\nalloc(cave,512,fixture.exe+10)\nlabel(back)\nlabel(data)\nregistersymbol(cave)\ncave:\nmov eax,[data]\nadd eax,#10\njmp back\ndata:\ndd (float)1.5\nfixture.exe+10:\njmp cave\nback:\n[DISABLE]\nfixture.exe+10:\ndb 90 90 90 90 90\nunregistersymbol(cave)\ndealloc(cave)";
    for width in [4, 8] {
        let memory = Memory::new(width);
        let mut engine = engine(&memory);
        let id = enable(&mut engine, script);
        assert_eq!(memory.bytes(0x10010, 1), [0xe9]);
        assert_eq!(engine.list()[0].allocations.len(), 1);
        assert_eq!(engine.list()[0].state, ActivationState::Enabled);
        engine
            .disable(
                id,
                Some(&section(script, false).unwrap()),
                &Cancellation::default(),
            )
            .unwrap();
        engine.disable(id, None, &Cancellation::default()).unwrap();
        assert_eq!(memory.bytes(0x10010, 5), [0x90; 5]);
        assert!(memory.state.lock().unwrap().allocations.is_empty());
        assert_eq!(
            memory.protection(0x10010).unwrap().protection,
            PageProtection(0x20)
        );
        assert!(engine.list().is_empty());
    }
}

#[test]
fn architecture_selects_target_in_direct_engine_calls() {
    for width in [4, 8] {
        let memory = Memory::new(width);
        let mut engine = engine(&memory);
        let script = "[32-BIT]\n10000:\ndb 32\n[/32-BIT]\n[64-BIT]\n10000:\ndb 64\n[/64-BIT]";
        let handle = engine
            .enable(script, script, &Cancellation::default())
            .unwrap();
        assert_eq!(
            memory.bytes(0x10000, 1),
            [if width == 4 { 0x32 } else { 0x64 }]
        );
        engine
            .disable(handle, None, &Cancellation::default())
            .unwrap();
        assert_eq!(memory.bytes(0x10000, 1), [0x90]);
    }
}
#[test]
fn failed_validation_never_writes_existing_memory() {
    for script in [
        "10000:\nnot_an_instruction eax",
        "assert(10000,FF)\n10000:\ndb 00",
        "label(x)\n10000:\njmp missing",
        "label(x)\nlabel(x)",
        "alloc(cave,512,10000)\n10000:\njmp 10000000000",
        "10000:\nloadlibrary(x)",
    ] {
        let memory = Memory::new(8);
        let mut engine = engine(&memory);
        assert!(
            engine
                .enable(script, script, &Cancellation::default())
                .is_err(),
            "{script}"
        );
        let state = memory.state.lock().unwrap();
        assert_eq!(state.writes, 0, "{script}");
        assert!(state.allocations.is_empty());
    }
}
#[test]
fn check_emits_no_writes_and_frees_temporary_allocations() {
    let memory = Memory::new(8);
    let mut engine = engine(&memory);
    engine
        .check(
            "alloc(x,512,10000)\nx:\nret\n10000:\njmp x",
            &Cancellation::default(),
        )
        .unwrap();
    let state = memory.state.lock().unwrap();
    assert_eq!(state.writes, 0);
    assert!(state.allocations.is_empty());
}
#[test]
fn partial_write_is_conditionally_rolled_back() {
    let memory = Memory::new(8);
    memory.state.lock().unwrap().partial = true;
    let mut engine = engine(&memory);
    assert!(
        engine
            .enable("s", "10000:\ndb 01 02 03 04", &Cancellation::default())
            .is_err()
    );
    assert_eq!(memory.bytes(0x10000, 4), [0x90; 4]);
    assert!(engine.list().is_empty());
    assert_eq!(
        memory.protection(0x10000).unwrap().protection,
        PageProtection(0x20)
    );
}
#[test]
fn changed_bytes_block_cleanup_and_retain_allocation() {
    let memory = Memory::new(8);
    let mut engine = engine(&memory);
    let id = enable(&mut engine, "alloc(x,512,10000)\nx:\nret\n10000:\ndb 01 02");
    memory.write(0x10000, &[3]).unwrap();
    assert!(engine.disable(id, None, &Cancellation::default()).is_err());
    assert_eq!(engine.list().len(), 1);
    assert_eq!(memory.state.lock().unwrap().allocations.len(), 1);
    assert_eq!(memory.bytes(0x10000, 2), [3, 2]);
    memory.write(0x10000, &[1]).unwrap();
    engine.recover(id).unwrap();
    assert_eq!(memory.bytes(0x10000, 2), [0x90; 2]);
}
#[test]
fn release_failure_is_queryable_and_retryable() {
    let memory = Memory::new(8);
    let mut engine = engine(&memory);
    let id = enable(&mut engine, "alloc(x,512)\nx:\nret");
    memory.state.lock().unwrap().release_fail = true;
    assert!(engine.disable(id, None, &Cancellation::default()).is_err());
    assert_eq!(engine.list()[0].state, ActivationState::RecoveryRequired);
    memory.state.lock().unwrap().release_fail = false;
    engine.recover(id).unwrap();
}

#[test]
fn restored_bytes_still_require_a_successful_instruction_flush() {
    let memory = Memory::new(8);
    let mut engine = engine(&memory);
    let id = enable(&mut engine, "alloc(x,512)\nx:\nret\n10000:\ndb 01");
    memory.state.lock().unwrap().flush_fail = true;
    assert!(engine.disable(id, None, &Cancellation::default()).is_err());
    assert_eq!(memory.bytes(0x10000, 1), [0x90]);
    assert!(engine.recover(id).is_err());
    assert_eq!(memory.state.lock().unwrap().allocations.len(), 1);
    assert!(engine.list()[0].patches.iter().any(|p| p.flush_required));
    memory.state.lock().unwrap().flush_fail = false;
    engine.recover(id).unwrap();
    assert!(engine.list().is_empty());
    assert!(memory.state.lock().unwrap().allocations.is_empty());
}
#[test]
fn overlapping_scripts_and_foreign_handles_are_rejected() {
    let memory = Memory::new(8);
    let mut a = engine(&memory);
    let mut b = engine(&memory);
    let id = enable(&mut a, "10000:\ndb 01 02");
    assert!(
        a.enable("other", "10001:\ndb 03", &Cancellation::default())
            .is_err()
    );
    assert!(b.disable(id, None, &Cancellation::default()).is_err());
    a.disable(id, None, &Cancellation::default()).unwrap();
}
#[test]
fn fullaccess_conflicts_cover_complete_pages() {
    for width in [4, 8] {
        for (script, address) in [
            ("fullaccess(10000,1)", 0x10010),
            ("fullaccess(10001,1)", 0x10010),
            ("fullaccess(10FFF,2)", 0x11010),
        ] {
            let memory = Memory::new(width);
            let mut engine = engine(&memory);
            let id = enable(&mut engine, &format!("{address:X}:\ndb 01"));
            let (writes, protects) = {
                let state = memory.state.lock().unwrap();
                (state.writes, state.protects)
            };
            let error = engine
                .enable(script, script, &Cancellation::default())
                .unwrap_err();
            assert!(error.to_string().contains("fullaccess overlaps"), "{error}");
            {
                let state = memory.state.lock().unwrap();
                assert_eq!(state.writes, writes);
                assert_eq!(state.protects, protects);
            }
            assert_eq!(engine.list().len(), 1);
            assert_eq!(engine.list()[0].state, ActivationState::Enabled);
            assert_eq!(memory.bytes(address, 1), [1]);
            engine.disable(id, None, &Cancellation::default()).unwrap();
            assert!(engine.list().is_empty());
            assert_eq!(memory.bytes(address, 1), [0x90]);
            assert_eq!(
                memory.protection(address).unwrap().protection,
                PageProtection(0x20)
            );
        }
    }
}
#[test]
fn fullaccess_aligned_end_does_not_claim_the_next_page() {
    for width in [4, 8] {
        for script in ["fullaccess(10000,1000)", "fullaccess(10FFF,1)"] {
            let memory = Memory::new(width);
            let mut engine = engine(&memory);
            let patch = enable(&mut engine, "11010:\ndb 01");
            let protection = enable(&mut engine, script);
            assert_eq!(
                memory.protection(0x10000).unwrap().protection,
                PageProtection::EXECUTE_READ_WRITE
            );
            assert_eq!(
                memory.protection(0x11000).unwrap().protection,
                PageProtection(0x20)
            );
            engine
                .disable(patch, None, &Cancellation::default())
                .unwrap();
            engine
                .disable(protection, None, &Cancellation::default())
                .unwrap();
            assert_eq!(memory.bytes(0x11010, 1), [0x90]);
            assert!(engine.list().is_empty());
        }
    }
}
#[test]
fn target_exit_discards_only_local_state() {
    let memory = Memory::new(8);
    let mut engine = engine(&memory);
    let id = enable(&mut engine, "10000:\ndb 01");
    let writes = memory.state.lock().unwrap().writes;
    memory.alive.store(false, Ordering::Relaxed);
    engine.disable(id, None, &Cancellation::default()).unwrap();
    assert_eq!(memory.state.lock().unwrap().writes, writes);
    assert!(engine.list().is_empty());
}
#[test]
fn first_aob_match_and_raw_readmem() {
    let memory = Memory::new(4);
    memory.write(0x10010, &[1, 2, 3, 4]).unwrap();
    memory.write(0x10020, &[1, 2, 3, 4]).unwrap();
    let mut engine = engine(&memory);
    let id = enable(
        &mut engine,
        "aobscanmodule(hit,fixture.exe,01 02 ?? 04)\nregistersymbol(hit)\n10030:\nreadmem(hit,4)",
    );
    assert_eq!(engine.list()[0].symbols["hit"], 0x10010);
    assert_eq!(memory.bytes(0x10030, 4), [1, 2, 3, 4]);
    engine.disable(id, None, &Cancellation::default()).unwrap();
}
#[test]
fn missing_or_incomplete_aob_fails() {
    let memory = Memory::new(4);
    let mut engine = engine(&memory);
    assert!(
        engine
            .check(
                "aobscanregion(hit,10000,11000,01 02)",
                &Cancellation::default()
            )
            .is_err()
    );
    memory.state.lock().unwrap().incomplete = true;
    assert!(
        engine
            .check(
                "aobscanregion(hit,10000,11000,90 90)",
                &Cancellation::default()
            )
            .is_err()
    );
}
#[test]
fn near_allocation_and_fullaccess_ownership() {
    let memory = Memory::new(8);
    let mut engine = engine(&memory);
    memory.state.lock().unwrap().far = true;
    assert!(
        engine
            .enable(
                "x",
                "alloc(x,512,10000)\n10000:\njmp x",
                &Cancellation::default()
            )
            .is_err()
    );
    assert!(memory.state.lock().unwrap().allocations.is_empty());
    let id = enable(&mut engine, "fullaccess(10000,100)\n10000:\ndb 01");
    assert_eq!(
        memory.protection(0x10000).unwrap().protection,
        PageProtection::EXECUTE_READ_WRITE
    );
    assert!(
        engine
            .enable("b", "10010:\ndb 02", &Cancellation::default())
            .is_err()
    );
    engine.disable(id, None, &Cancellation::default()).unwrap();
    assert_eq!(
        memory.protection(0x10000).unwrap().protection,
        PageProtection(0x20)
    );
}
