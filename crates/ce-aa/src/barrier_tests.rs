use crate::*;
use ce_core::{Cancellation, MemoryAccess, ProcessIdentity, Symbols};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

struct Barriers {
    memory: Arc<tests::Memory>,
    symbols: Symbols,
    requests: Mutex<Vec<ExecutionInfo>>,
    pending: AtomicBool,
    exit_on_poll: AtomicBool,
    cancel: Option<Cancellation>,
}
impl AaExecutor for Barriers {
    fn start(&self, request: &ExecutionInfo) -> ce_core::Result<ExecutionProgress> {
        assert!(self.symbols.try_write().is_ok());
        assert_eq!(self.memory.bytes(request.entry.unwrap(), 1), [0xc3]);
        let mut requests = self.requests.lock().unwrap();
        if requests.is_empty() {
            assert_eq!(self.memory.bytes(0x10000, 2), [0x11, 0x90]);
            assert_eq!(self.memory.protection(0x11000)?.protection.0, 0x20);
        } else {
            assert_eq!(self.memory.bytes(0x10000, 2), [0x11, 0x22]);
        }
        assert_eq!(
            self.memory.state.lock().unwrap().events.last().unwrap().0,
            "flush"
        );
        self.memory
            .state
            .lock()
            .unwrap()
            .events
            .push(("start", request.id));
        requests.push(request.clone());
        if let Some(cancel) = &self.cancel {
            cancel.cancel();
        }
        Ok(ExecutionProgress::Running)
    }
    fn poll(&self, id: u64, _: ProcessIdentity) -> ce_core::Result<ExecutionProgress> {
        assert!(self.symbols.try_write().is_ok());
        if self.exit_on_poll.load(Ordering::Relaxed) {
            self.memory.alive.store(false, Ordering::Relaxed);
            return Err(ce_core::Error::ProcessExited);
        }
        if self.pending.load(Ordering::Relaxed) {
            return Ok(ExecutionProgress::Running);
        }
        // A worker may change data read during planning. Later stages use the saved bytes.
        self.memory.write(0x10002, &[0x33])?;
        self.memory.state.lock().unwrap().events.push(("wait", id));
        Ok(ExecutionProgress::Completed {
            exit_code: Some(7),
            library: None,
        })
    }
    fn exports(&self, _: ProcessIdentity) -> ce_core::Result<Vec<ExportSymbol>> {
        Ok(Vec::new())
    }
    fn forget_exited(&self, _: ProcessIdentity) {}
}
fn engine(pending: bool, cancel: Option<Cancellation>) -> (Engine, Arc<Barriers>) {
    let memory = tests::Memory::new(8);
    let symbols: Symbols = Arc::default();
    let backend = Arc::new(Barriers {
        memory: memory.clone(),
        symbols: symbols.clone(),
        requests: Mutex::default(),
        pending: AtomicBool::new(pending),
        exit_on_poll: AtomicBool::new(false),
        cancel,
    });
    (
        Engine::with_executor(memory, symbols, backend.clone()),
        backend,
    )
}
fn script(timeout: &str) -> String {
    format!(
        "alloc(worker,64)\nregistersymbol(worker)\nworker:\nret\n10000:\ndb 11\ncreatethreadandwait(worker{timeout})\n10001:\ndb 22\nfullaccess(11000,1)\n10003:\nreadmem(10002,1)\ncreatethread(worker)"
    )
}
#[test]
fn barriers_commit_fixed_stages_and_start_async_threads_after_the_final_stage() {
    let (mut engine, backend) = engine(false, None);
    let source = script(",10");
    engine.check(&source, &Cancellation::default()).unwrap();
    assert!(backend.requests.lock().unwrap().is_empty());
    let handle = engine
        .enable(&source, &source, &Cancellation::default())
        .unwrap();
    assert_eq!(backend.memory.bytes(0x10000, 4), [0x11, 0x22, 0x33, 0x90]);
    let calls = backend.requests.lock().unwrap().clone();
    assert_eq!(
        calls.iter().map(|r| r.kind).collect::<Vec<_>>(),
        [
            ExecutionKind::CreateThreadAndWait,
            ExecutionKind::CreateThread
        ]
    );
    let events = backend.memory.state.lock().unwrap().events.clone();
    let first = events
        .iter()
        .position(|e| *e == ("start", calls[0].id))
        .unwrap();
    let wait = events
        .iter()
        .position(|e| *e == ("wait", calls[0].id))
        .unwrap();
    let later = events
        .iter()
        .position(|e| *e == ("write", 0x10001))
        .unwrap();
    assert!(first < wait && wait < later);
    engine
        .disable(handle, None, &Cancellation::default())
        .unwrap();
    assert_eq!(backend.memory.bytes(0x10000, 2), [0x90, 0x90]);
    assert_eq!(
        backend.memory.protection(0x11000).unwrap().protection.0,
        0x20
    );
}
#[test]
fn timeout_and_cancel_keep_uncommitted_bytes_and_owned_resources_for_recovery() {
    for cancelled in [false, true] {
        let cancel = Cancellation::default();
        let (mut engine, backend) = engine(true, cancelled.then(|| cancel.clone()));
        let source = script(if cancelled { ",0" } else { ",1" });
        assert!(engine.enable(&source, &source, &cancel).is_err());
        assert_eq!(backend.requests.lock().unwrap().len(), 1);
        assert_eq!(backend.memory.bytes(0x10000, 2), [0x11, 0x90]);
        assert_eq!(
            backend.memory.protection(0x11000).unwrap().protection.0,
            0x20
        );
        assert!(!backend.memory.state.lock().unwrap().allocations.is_empty());
        let records = engine.aa_executions().unwrap();
        assert_eq!(
            records[0].state,
            if cancelled {
                ExecutionState::Cancelled
            } else {
                ExecutionState::TimedOut
            }
        );
        let handle = engine.list()[0].handle;
        engine.begin_disable(handle).unwrap();
        engine
            .stop_prepared(handle, None, &Cancellation::default())
            .unwrap();
        assert!(
            engine
                .finish_disable(handle, &Cancellation::default(), Duration::ZERO)
                .is_err()
        );
        backend.pending.store(false, Ordering::Relaxed);
        engine
            .disable(
                handle,
                Some("createthread(worker)"),
                &Cancellation::default(),
            )
            .unwrap();
        assert_eq!(backend.requests.lock().unwrap().len(), 1);
        assert!(backend.memory.state.lock().unwrap().allocations.is_empty());
    }
}
#[test]
fn all_later_instructions_and_dependencies_are_prechecked_before_a_barrier_runs() {
    for suffix in ["\ninvalid_opcode", "\n10000:\ndb 22", "\nassert(10001,00)"] {
        let (mut engine, backend) = engine(false, None);
        let source = format!("{}{suffix}", script(",10"));
        assert!(
            engine
                .enable(&source, &source, &Cancellation::default())
                .is_err()
        );
        assert!(backend.requests.lock().unwrap().is_empty());
        assert_eq!(backend.memory.bytes(0x10000, 2), [0x90, 0x90]);
        assert!(backend.memory.state.lock().unwrap().allocations.is_empty());
    }
}
#[test]
fn thread_timeouts_are_decimal_and_zero_negative_or_missing_mean_unlimited() {
    for (literal, expected) in [
        ("", None),
        (",0", None),
        (",-1", None),
        (",10", Some(10)),
        (",123", Some(123)),
    ] {
        let memory: Arc<dyn MemoryAccess> = tests::Memory::new(8);
        let mut private = Vec::new();
        let plan = crate::planner::prepare(
            &memory,
            &Default::default(),
            &PreparedScript::plain(format!("createthreadandwait(10000{literal})")),
            &Default::default(),
            crate::planner::Resources {
                private: &mut private,
                globals: &Default::default(),
                created: &mut Vec::new(),
                exports: Default::default(),
            },
            false,
            &Cancellation::default(),
        )
        .unwrap();
        assert_eq!(
            plan.threads[0].mode,
            crate::planner::ThreadMode::Wait {
                timeout_ms: expected
            }
        );
    }
    let (mut engine, _) = engine(false, None);
    for literal in [",0x10", ",#10", ",1.5", ",9223372036854775808", ",1,2"] {
        assert!(
            engine
                .check(
                    &format!("createthreadandwait(10000{literal})"),
                    &Cancellation::default()
                )
                .is_err()
        );
    }
    let memory = tests::Memory::new(4);
    assert!(
        tests::engine(&memory)
            .check("createthreadandwait(10000)", &Cancellation::default())
            .unwrap_err()
            .message
            .contains("native x64")
    );
}

#[test]
fn disable_barriers_do_not_block_the_stop_phase_or_replay_uncommitted_stages() {
    let (mut engine, backend) = engine(true, None);
    let enable = "alloc(worker,64)\nregistersymbol(worker)\nworker:\nret\n10000:\ndb 11";
    let handle = engine
        .enable(enable, enable, &Cancellation::default())
        .unwrap();
    let stop =
        PreparedScript::plain("createthreadandwait(worker)\n10001:\ndb 22\ncreatethread(worker)");
    assert!(engine.begin_disable(handle).unwrap());
    engine
        .stop_prepared(handle, Some(&stop), &Cancellation::default())
        .unwrap();
    assert_eq!(backend.requests.lock().unwrap().len(), 1);
    assert_eq!(backend.memory.bytes(0x10001, 1), [0x90]);
    assert!(
        engine
            .finish_disable(handle, &Cancellation::default(), Duration::ZERO)
            .is_err()
    );
    backend.pending.store(false, Ordering::Relaxed);
    engine
        .disable(handle, Some(&stop.text), &Cancellation::default())
        .unwrap();
    assert_eq!(backend.requests.lock().unwrap().len(), 1);
    assert_eq!(backend.memory.bytes(0x10000, 2), [0x90, 0x90]);
    assert!(backend.memory.state.lock().unwrap().allocations.is_empty());
}

#[test]
fn target_exit_during_a_disable_barrier_retires_without_restoration() {
    let (mut engine, backend) = engine(true, None);
    let source = "alloc(worker,64)\nregistersymbol(worker)\nworker:\nret\n10000:\ndb 11";
    let handle = engine
        .enable(source, source, &Cancellation::default())
        .unwrap();
    engine.begin_disable(handle).unwrap();
    engine
        .stop_prepared(
            handle,
            Some(&PreparedScript::plain("createthreadandwait(worker)")),
            &Cancellation::default(),
        )
        .unwrap();
    let events = backend.memory.state.lock().unwrap().events.clone();
    backend.exit_on_poll.store(true, Ordering::Relaxed);
    engine
        .finish_disable(handle, &Cancellation::default(), Duration::from_secs(1))
        .unwrap();
    assert!(engine.list().is_empty());
    assert!(engine.aa_executions().unwrap().is_empty());
    assert!(backend.symbols.read().unwrap().is_empty());
    assert_eq!(backend.memory.state.lock().unwrap().events, events);
}
