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
        let mut exports = vec![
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
        ];
        for name in ["add", "lock", "rep", "movsb", "eax", "dword", "ptr"] {
            for (module, address) in [("first.dll", 0x1_8000_0300), ("second.dll", 0x1_9000_0300)] {
                exports.push(ExportSymbol {
                    module: module.into(),
                    name: name.into(),
                    address,
                });
            }
        }
        Ok(exports)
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

fn loaded_engine(symbols: ce_core::Symbols) -> (Arc<tests::Memory>, Engine) {
    let memory = tests::Memory::new(8);
    let mut engine = Engine::with_executor(memory.clone(), symbols, Arc::new(Libraries::default()));
    engine
        .load_library(
            PathBuf::from("fixture.dll"),
            source(),
            None,
            &Cancellation::default(),
        )
        .unwrap();
    (memory, engine)
}

#[test]
fn ambiguous_exports_preserve_literal_bytes_and_instruction_syntax() {
    let (memory, mut engine) = loaded_engine(Arc::default());
    let script = r#"10000:
db "Shared", 'Shared', 00
dd add
dq first.dll.Shared, "second.dll".Shared
mov rax,'Shared'
add eax,1
lock add dword ptr [rax],1
rep movsb"#;
    engine.check(script, &Cancellation::default()).unwrap();
    assert_eq!(memory.state.lock().unwrap().writes, 0);
    let handle = engine
        .enable(script, script, &Cancellation::default())
        .unwrap();
    let mut expected = b"SharedShared\0".to_vec();
    expected.extend_from_slice(&0xadd_u32.to_le_bytes());
    expected.extend_from_slice(&0x1_8000_0200_u64.to_le_bytes());
    expected.extend_from_slice(&0x1_9000_0200_u64.to_le_bytes());
    expected.extend_from_slice(&[
        0x48, 0xb8, b'S', b'h', b'a', b'r', b'e', b'd', 0, 0, 0x83, 0xc0, 1, 0xf0, 0x83, 0, 1,
        0xf3, 0xa4,
    ]);
    assert_eq!(memory.bytes(0x10000, expected.len()), expected);
    engine
        .disable(handle, None, &Cancellation::default())
        .unwrap();
    assert_eq!(
        memory.bytes(0x10000, expected.len()),
        vec![0x90; expected.len()]
    );
    assert!(
        engine
            .check("10000:\ndd \"Shared\"", &Cancellation::default())
            .unwrap_err()
            .message
            .contains("string data is supported by db only")
    );
}

#[test]
fn ambiguous_export_references_still_report_the_source_line() {
    let (memory, mut engine) = loaded_engine(Arc::default());
    for (script, line) in [
        ("10000:\ndq Shared", 2),
        ("10000:\ndb \"literal\", Shared", 2),
        ("10000:\nmov rax,Shared", 2),
        ("10000:\nmov rax,[Shared+rax]", 2),
        ("10000:\ncall Shared", 2),
        ("10000:\nmov rax,\"Shared\"", 2),
        ("Shared:", 1),
        ("10000:\nreadmem(Shared,1)", 2),
        ("10000:\nfullaccess(Shared,1)", 2),
        ("alloc(buffer,Shared)", 1),
        ("10000:\nregistersymbol(Shared)", 2),
        ("createthread(Shared)", 1),
    ] {
        let error = engine.check(script, &Cancellation::default()).unwrap_err();
        assert_eq!(error.line, line, "{script}: {error}");
        assert!(
            error.message.contains("ambiguous module export: shared"),
            "{script}: {error}"
        );
    }
    let state = memory.state.lock().unwrap();
    assert_eq!(state.writes, 0);
    assert!(state.allocations.is_empty());
}

#[test]
fn explicit_symbols_take_precedence_over_ambiguous_exports() {
    let registered = Arc::new(RwLock::new(BTreeMap::from([("shared".into(), 0x55)])));
    let (memory, mut engine) = loaded_engine(registered.clone());
    let script = "10000:\ndq Shared\nmov eax,Shared";
    let handle = engine
        .enable(script, script, &Cancellation::default())
        .unwrap();
    assert_eq!(
        memory.bytes(0x10000, 13),
        [0x55, 0, 0, 0, 0, 0, 0, 0, 0xb8, 0x55, 0, 0, 0]
    );
    engine
        .disable(handle, None, &Cancellation::default())
        .unwrap();
    assert_eq!(registered.read().unwrap()["shared"], 0x55);

    let (memory, mut engine) = loaded_engine(Arc::default());
    let script = "alloc(Shared,8)\nShared:\ndb 11\nregistersymbol(Shared)";
    let handle = engine
        .enable(script, script, &Cancellation::default())
        .unwrap();
    let address = engine.list()[0].allocations[0].address;
    assert_eq!(memory.bytes(address, 1), [0x11]);
    engine
        .disable(handle, None, &Cancellation::default())
        .unwrap();
    assert!(memory.state.lock().unwrap().allocations.is_empty());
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
