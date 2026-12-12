use crate::*;
use ce_core::{Cancellation, ProcessIdentity, Symbols};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

struct Threads {
    memory: Arc<tests::Memory>,
    symbols: Symbols,
    calls: Mutex<Vec<ExecutionInfo>>,
    fail_at: AtomicUsize,
    ignore_stop: AtomicBool,
}
impl AaExecutor for Threads {
    fn start(&self, request: &ExecutionInfo) -> ce_core::Result<ExecutionProgress> {
        assert!(
            self.symbols.try_write().is_ok(),
            "native start must run outside the symbol lock"
        );
        assert_eq!(self.memory.bytes(request.entry.unwrap(), 1), [0xc3]);
        assert!(
            self.symbols
                .read()
                .unwrap()
                .values()
                .any(|address| *address == request.entry.unwrap() - 1)
        );
        assert_eq!(
            self.memory.state.lock().unwrap().events.last().unwrap().0,
            "flush"
        );
        let mut calls = self.calls.lock().unwrap();
        calls.push(request.clone());
        if calls.len() == self.fail_at.load(Ordering::Relaxed) {
            return Err(ce_core::invalid("mock thread start failure"));
        }
        Ok(ExecutionProgress::Running)
    }
    fn poll(&self, id: u64, _: ProcessIdentity) -> ce_core::Result<ExecutionProgress> {
        assert!(
            self.symbols.try_write().is_ok(),
            "native wait must run outside the symbol lock"
        );
        let calls = self.calls.lock().unwrap();
        let request = calls.iter().find(|r| r.id == id).unwrap();
        Ok(
            if !self.ignore_stop.load(Ordering::Relaxed)
                && self.memory.bytes(request.entry.unwrap() - 1, 1) == [1]
            {
                ExecutionProgress::Completed {
                    exit_code: Some(0),
                    library: None,
                }
            } else {
                ExecutionProgress::Running
            },
        )
    }
    fn exports(&self, _: ProcessIdentity) -> ce_core::Result<Vec<ExportSymbol>> {
        Ok(Vec::new())
    }
    fn forget_exited(&self, _: ProcessIdentity) {}
}
fn engine() -> (Engine, Arc<Threads>) {
    let memory = tests::Memory::new(8);
    let symbols: Symbols = Arc::default();
    let backend = Arc::new(Threads {
        memory: memory.clone(),
        symbols: symbols.clone(),
        calls: Mutex::default(),
        fail_at: AtomicUsize::new(usize::MAX),
        ignore_stop: AtomicBool::new(false),
    });
    (
        Engine::with_executor(memory, symbols, backend.clone()),
        backend,
    )
}
fn script(suffix: &str) -> String {
    format!(
        "alloc(buffer_{suffix},64)\nlabel(stop_{suffix})\nlabel(entry_{suffix})\nregistersymbol(stop_{suffix})\nbuffer_{suffix}:\nstop_{suffix}:\ndb 00\nentry_{suffix}:\nret\ncreatethread(entry_{suffix})"
    )
}
#[test]
fn thread_start_follows_writes_flushes_and_publication_and_checks_do_not_start() {
    let (mut engine, backend) = engine();
    let source = script("a");
    engine.check(&source, &Cancellation::default()).unwrap();
    assert!(backend.calls.lock().unwrap().is_empty());
    let handle = engine
        .enable(&source, &source, &Cancellation::default())
        .unwrap();
    let stop = backend.symbols.read().unwrap()["stop_a"];
    let records = engine.aa_executions().unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].activation, Some(handle));
    assert!(records[0].active);
    engine
        .disable(
            handle,
            Some("stop_a:\ndb 01\nunregistersymbol(stop_a)\ndealloc(buffer_a)"),
            &Cancellation::default(),
        )
        .unwrap();
    assert!(backend.memory.state.lock().unwrap().allocations.is_empty());
    assert!(!backend.symbols.read().unwrap().contains_key("stop_a"));
    assert!(
        backend
            .memory
            .state
            .lock()
            .unwrap()
            .events
            .contains(&("write", stop))
    );
    assert_eq!(
        engine.aa_executions().unwrap()[0].state,
        ExecutionState::Completed
    );
}
#[test]
fn partial_start_retains_a_stop_opportunity_and_retry_does_not_replay() {
    let (mut engine, backend) = engine();
    backend.fail_at.store(2, Ordering::Relaxed);
    let source = format!("{}\ncreatethread(entry_a)", script("a"));
    assert!(
        engine
            .enable(&source, &source, &Cancellation::default())
            .is_err()
    );
    let handle = engine.list()[0].handle;
    assert_eq!(engine.list()[0].state, ActivationState::RecoveryRequired);
    assert!(!backend.memory.state.lock().unwrap().allocations.is_empty());
    assert!(engine.begin_disable(handle).unwrap());
    backend.ignore_stop.store(true, Ordering::Relaxed);
    engine
        .stop_prepared(
            handle,
            Some(&PreparedScript::plain("stop_a:\ndb 01")),
            &Cancellation::default(),
        )
        .unwrap();
    assert!(
        engine
            .finish_disable(handle, &Cancellation::default(), Duration::ZERO)
            .is_err()
    );
    assert!(!backend.memory.state.lock().unwrap().allocations.is_empty());
    assert_eq!(backend.calls.lock().unwrap().len(), 2);
    backend.ignore_stop.store(false, Ordering::Relaxed);
    engine
        .disable(
            handle,
            Some("createthread(entry_a)"),
            &Cancellation::default(),
        )
        .unwrap();
    assert!(engine.list().is_empty());
    assert_eq!(backend.calls.lock().unwrap().len(), 2);
    assert!(backend.memory.state.lock().unwrap().allocations.is_empty());
}
#[test]
fn unrelated_live_threads_keep_patch_only_activation_resources_until_collective_cleanup() {
    let (mut engine, backend) = engine();
    let source = script("a");
    let a = engine
        .enable(&source, &source, &Cancellation::default())
        .unwrap();
    let b_source = "alloc(other,8)\n10000:\ndb 01";
    let b = engine
        .enable(b_source, b_source, &Cancellation::default())
        .unwrap();
    engine.begin_disable(b).unwrap();
    engine
        .stop_prepared(b, None, &Cancellation::default())
        .unwrap();
    assert!(
        engine
            .finish_disable(b, &Cancellation::default(), Duration::ZERO)
            .is_err()
    );
    assert_eq!(backend.memory.bytes(0x10000, 1), [1]);
    assert_eq!(backend.memory.state.lock().unwrap().allocations.len(), 2);
    engine.begin_disable(a).unwrap();
    engine
        .stop_prepared(
            a,
            Some(&PreparedScript::plain("stop_a:\ndb 01")),
            &Cancellation::default(),
        )
        .unwrap();
    engine
        .finish_disable(a, &Cancellation::default(), Duration::from_secs(1))
        .unwrap();
    engine
        .finish_disable(b, &Cancellation::default(), Duration::from_secs(1))
        .unwrap();
    assert_eq!(backend.memory.bytes(0x10000, 1), [0x90]);
    assert!(backend.memory.state.lock().unwrap().allocations.is_empty());
}
#[test]
fn x86_threads_and_changed_identity_are_rejected_without_native_execution() {
    let memory = tests::Memory::new(4);
    let mut engine = tests::engine(&memory);
    assert!(
        engine
            .check(&script("x86"), &Cancellation::default())
            .unwrap_err()
            .message
            .contains("native x64")
    );
    assert!(memory.state.lock().unwrap().allocations.is_empty());
    let (mut engine, backend) = self::engine();
    let source = script("a");
    let handle = engine
        .enable(&source, &source, &Cancellation::default())
        .unwrap();
    let writes = backend.memory.state.lock().unwrap().writes;
    backend.memory.state.lock().unwrap().creation_offset = 1;
    assert!(
        engine
            .disable(handle, Some("stop_a:\ndb 01"), &Cancellation::default())
            .is_err()
    );
    assert_eq!(backend.memory.state.lock().unwrap().writes, writes);
    backend.memory.alive.store(false, Ordering::Relaxed);
    engine
        .disable(handle, None, &Cancellation::default())
        .unwrap();
    assert!(engine.aa_executions().unwrap().is_empty());
    assert_eq!(backend.memory.state.lock().unwrap().writes, writes);
}

#[test]
fn unrelated_restoration_conflicts_do_not_prevent_private_stop_writes() {
    let (mut engine, backend) = engine();
    let source = format!("{}\n10000:\ndb 01", script("a"));
    let handle = engine
        .enable(&source, &source, &Cancellation::default())
        .unwrap();
    ce_core::MemoryAccess::write(&*backend.memory, 0x10000, &[3]).unwrap();
    assert!(
        engine
            .disable(handle, Some("stop_a:\ndb 01"), &Cancellation::default())
            .is_err()
    );
    assert_eq!(
        engine.aa_executions().unwrap()[0].state,
        ExecutionState::Completed
    );
    assert!(!backend.memory.state.lock().unwrap().allocations.is_empty());
    ce_core::MemoryAccess::write(&*backend.memory, 0x10000, &[1]).unwrap();
    engine
        .disable(handle, None, &Cancellation::default())
        .unwrap();
    assert_eq!(backend.memory.bytes(0x10000, 1), [0x90]);
    assert!(backend.memory.state.lock().unwrap().allocations.is_empty());
}

#[test]
fn failed_first_thread_restores_published_globals_before_releasing_allocations() {
    let (mut engine, backend) = engine();
    backend.fail_at.store(1, Ordering::Relaxed);
    let source = format!("{}\nglobalalloc(shared,8)\nshared:\ndq 42", script("a"));
    assert!(
        engine
            .enable(&source, &source, &Cancellation::default())
            .is_err()
    );
    assert!(engine.list().is_empty());
    assert!(engine.globals().unwrap().is_empty());
    assert!(backend.symbols.read().unwrap().is_empty());
    assert!(backend.memory.state.lock().unwrap().allocations.is_empty());
    assert_eq!(
        engine.aa_executions().unwrap()[0].state,
        ExecutionState::Failed
    );
}

#[test]
fn resource_free_checks_remain_available_while_a_worker_is_active() {
    let (mut engine, backend) = engine();
    let source = script("a");
    let handle = engine
        .enable(&source, &source, &Cancellation::default())
        .unwrap();
    engine
        .check("define(value,42)", &Cancellation::default())
        .unwrap();
    assert_eq!(engine.list().len(), 1);
    assert_eq!(backend.calls.lock().unwrap().len(), 1);
    engine
        .disable(handle, Some("stop_a:\ndb 01"), &Cancellation::default())
        .unwrap();
}

#[test]
fn independent_stop_flags_on_one_page_share_protection_changes_until_cleanup() {
    let (mut engine, backend) = engine();
    let a_source = format!("{}\n10000:\ndb 11", script("a"));
    let b_source = format!("{}\n10001:\ndb 22", script("b"));
    let a = engine
        .enable(&a_source, &a_source, &Cancellation::default())
        .unwrap();
    let b = engine
        .enable(&b_source, &b_source, &Cancellation::default())
        .unwrap();
    for (handle, stop) in [
        (a, "stop_a:\ndb 01\n10000:\ndb 33"),
        (b, "stop_b:\ndb 01\n10001:\ndb 44"),
    ] {
        engine.begin_disable(handle).unwrap();
        engine
            .stop_prepared(
                handle,
                Some(&PreparedScript::plain(stop)),
                &Cancellation::default(),
            )
            .unwrap();
    }
    assert_eq!(backend.memory.bytes(0x10000, 2), [0x33, 0x44]);
    for handle in [a, b] {
        engine
            .finish_disable(handle, &Cancellation::default(), Duration::from_secs(1))
            .unwrap();
    }
    assert_eq!(backend.memory.bytes(0x10000, 2), [0x33, 0x44]);
    assert_eq!(
        ce_core::MemoryAccess::protection(&*backend.memory, 0x10000)
            .unwrap()
            .protection
            .0,
        0x20
    );
    assert!(backend.memory.state.lock().unwrap().allocations.is_empty());
}
