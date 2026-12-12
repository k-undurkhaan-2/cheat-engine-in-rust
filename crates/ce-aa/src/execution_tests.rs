use crate::*;
use ce_core::{Cancellation, ProcessIdentity};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

#[derive(Default)]
struct Libraries {
    requests: Mutex<Vec<ExecutionInfo>>,
    pending: AtomicBool,
    done: AtomicBool,
    fail: AtomicBool,
    forgotten: AtomicUsize,
    cancel_on_start: Option<Cancellation>,
}
impl Libraries {
    fn library(request: &ExecutionInfo, reused: bool) -> LibraryInfo {
        LibraryInfo {
            target: request.target,
            path: request.path.clone().unwrap(),
            base: 0x1_8000_0000,
            reused,
        }
    }
}
impl AaExecutor for Libraries {
    fn start(&self, request: &ExecutionInfo) -> ce_core::Result<ExecutionProgress> {
        assert_ne!(request.id, 0);
        assert_eq!(request.state, ExecutionState::Pending);
        let mut requests = self.requests.lock().unwrap();
        let reused = requests.iter().any(|r| r.path == request.path);
        requests.push(request.clone());
        if self.fail.load(Ordering::Relaxed) {
            return Err(ce_core::invalid("mock library start failure"));
        }
        if let Some(cancel) = &self.cancel_on_start {
            cancel.cancel();
        }
        Ok(if self.pending.load(Ordering::Relaxed) {
            ExecutionProgress::Running
        } else {
            ExecutionProgress::Completed {
                exit_code: Some(0x8000_0000),
                library: Some(Self::library(request, reused)),
            }
        })
    }
    fn poll(&self, id: u64, target: ProcessIdentity) -> ce_core::Result<ExecutionProgress> {
        let requests = self.requests.lock().unwrap();
        let request = requests
            .iter()
            .find(|r| r.id == id && r.target == target)
            .unwrap();
        Ok(if self.done.load(Ordering::Relaxed) {
            ExecutionProgress::Completed {
                exit_code: Some(0x8000_0000),
                library: Some(Self::library(request, false)),
            }
        } else {
            ExecutionProgress::Running
        })
    }
    fn exports(&self, _: ProcessIdentity) -> ce_core::Result<Vec<ExportSymbol>> {
        if self.requests.lock().unwrap().is_empty() {
            return Ok(Vec::new());
        }
        Ok(vec![
            ExportSymbol {
                module: "first.dll".into(),
                name: "Unique".into(),
                address: 0x1_8000_0100,
            },
            ExportSymbol {
                module: "first.dll".into(),
                name: "Shared".into(),
                address: 0x1_8000_0200,
            },
            ExportSymbol {
                module: "second.dll".into(),
                name: "Shared".into(),
                address: 0x1_9000_0200,
            },
        ])
    }
    fn forget_exited(&self, _: ProcessIdentity) {
        self.forgotten.fetch_add(1, Ordering::Relaxed);
    }
}
fn source() -> ExecutionSource {
    ExecutionSource {
        source: "loadlibrary(fixture)\ninvalid_opcode".into(),
        location: SourceLocation {
            origin: SourceOrigin::file("script.cea"),
            line: 7,
        },
    }
}
#[test]
fn libraries_reuse_full_bases_keep_failures_and_do_not_publish_exports() {
    let memory = tests::Memory::new(8);
    let backend = Arc::new(Libraries::default());
    let symbols = Arc::new(RwLock::new(BTreeMap::from([("unique".into(), 0x44)])));
    let mut engine = Engine::with_executor(memory.clone(), symbols.clone(), backend.clone());
    let handle = engine
        .reserve("loadlibrary(fixture)\ninvalid_opcode")
        .unwrap();
    let first = engine
        .load_library(
            PathBuf::from("fixture.dll"),
            source(),
            Some(handle),
            &Cancellation::default(),
        )
        .unwrap();
    assert_eq!(first.library.unwrap().base, 0x1_8000_0000);
    assert_eq!(memory.state.lock().unwrap().writes, 0);
    let second = engine
        .load_library(
            PathBuf::from("fixture.dll"),
            source(),
            None,
            &Cancellation::default(),
        )
        .unwrap();
    assert!(second.library.unwrap().reused);
    engine
        .check(
            "10000:\ndq Unique, first.dll.Shared, \"second.dll\".Shared",
            &Cancellation::default(),
        )
        .unwrap();
    assert!(
        engine
            .check("10000:\ndq Shared", &Cancellation::default())
            .unwrap_err()
            .message
            .contains("ambiguous module export")
    );
    assert_eq!(
        *symbols.read().unwrap(),
        BTreeMap::from([("unique".into(), 0x44)])
    );
    assert!(
        engine
            .enable_reserved(
                handle,
                &PreparedScript::plain("invalid_opcode"),
                &Cancellation::default()
            )
            .is_err()
    );
    assert_eq!(engine.aa_libraries().unwrap().len(), 1);
    let records = engine.aa_executions().unwrap();
    assert_eq!(records[0].activation, Some(handle));
    assert_eq!(records[0].location.line, 7);
    assert!(records[0].source.contains("invalid_opcode"));
    backend.fail.store(true, Ordering::Relaxed);
    assert!(
        engine
            .load_library(
                PathBuf::from("failure.dll"),
                source(),
                None,
                &Cancellation::default()
            )
            .is_err()
    );
    assert_eq!(
        engine.aa_executions().unwrap().last().unwrap().state,
        ExecutionState::Failed
    );
}

#[test]
fn library_cancel_retry_identity_change_and_exit_preserve_observable_state() {
    let memory = tests::Memory::new(8);
    let cancel = Cancellation::default();
    let backend = Arc::new(Libraries {
        pending: AtomicBool::new(true),
        cancel_on_start: Some(cancel.clone()),
        ..Libraries::default()
    });
    let mut engine = Engine::with_executor(memory.clone(), Arc::default(), backend.clone());
    assert!(
        engine
            .load_library(PathBuf::from("pending.dll"), source(), None, &cancel)
            .is_err()
    );
    let record = engine.aa_executions().unwrap().remove(0);
    assert_eq!(record.state, ExecutionState::Cancelled);
    assert!(record.active);
    memory.state.lock().unwrap().creation_offset = 1;
    assert!(
        engine
            .aa_wait(record.id, Some(1), &Cancellation::default())
            .unwrap_err()
            .message
            .contains("identity changed")
    );
    memory.state.lock().unwrap().creation_offset = 0;
    backend.done.store(true, Ordering::Relaxed);
    assert_eq!(
        engine
            .aa_wait(record.id, Some(0), &Cancellation::default())
            .unwrap()
            .state,
        ExecutionState::Completed
    );
    assert_eq!(backend.requests.lock().unwrap().len(), 1);
    memory.alive.store(false, Ordering::Relaxed);
    assert!(engine.aa_executions().unwrap().is_empty());
    assert!(engine.aa_libraries().unwrap().is_empty());
    assert_ne!(backend.forgotten.load(Ordering::Relaxed), 0);
}

#[test]
fn x86_rejects_library_loading_before_calling_the_backend() {
    let backend = Arc::new(Libraries::default());
    let mut engine = Engine::with_executor(tests::Memory::new(4), Arc::default(), backend.clone());
    assert!(
        engine
            .load_library(
                PathBuf::from("fixture.dll"),
                source(),
                None,
                &Cancellation::default()
            )
            .unwrap_err()
            .message
            .contains("native x64")
    );
    assert!(backend.requests.lock().unwrap().is_empty());
}
