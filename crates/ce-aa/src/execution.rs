use crate::{ActivationHandle, SourceLocation};
use ce_core::{ProcessIdentity, Result, invalid};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug)]
pub struct ExecutionSource {
    pub source: String,
    pub location: SourceLocation,
}

pub fn library_argument(text: &str, line: usize) -> crate::syntax::AaResult<Option<String>> {
    let mut lexer = crate::source::Lexer::default();
    let crate::source::SourceLine::Asm(visible) = lexer.line(text) else {
        return Ok(None);
    };
    let text = visible.trim();
    let Some(open) = text.find('(') else {
        return Ok(None);
    };
    if !text[..open].trim().eq_ignore_ascii_case("loadlibrary") {
        return Ok(None);
    }
    if !text.ends_with(')') {
        return Err(crate::Diagnostic::new(
            line,
            "loadlibrary must end with ')'",
        ));
    }
    let mut args = crate::syntax::arguments(&text[open + 1..text.len() - 1], line)?;
    if args.len() != 1 {
        return Err(crate::Diagnostic::new(
            line,
            "loadlibrary expects one literal path",
        ));
    }
    Ok(args.pop())
}

#[derive(Default)]
pub(crate) struct ExportNamespace {
    pub symbols: BTreeMap<String, u64>,
    pub ambiguous: std::collections::BTreeSet<String>,
}
impl ExportNamespace {
    pub fn new(exports: Vec<ExportSymbol>) -> Self {
        let mut namespace = Self::default();
        for export in exports {
            for name in [
                export.name.to_ascii_lowercase(),
                format!("{}.{}", export.module, export.name).to_ascii_lowercase(),
            ] {
                if namespace
                    .symbols
                    .insert(name.clone(), export.address)
                    .is_some()
                {
                    namespace.ambiguous.insert(name);
                }
            }
        }
        for name in &namespace.ambiguous {
            namespace.symbols.remove(name);
        }
        namespace
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionKind {
    LoadLibrary,
    CreateThread,
    CreateThreadAndWait,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionState {
    Pending,
    Running,
    Completed,
    Failed,
    TimedOut,
    Cancelled,
    TargetExited,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LibraryInfo {
    pub target: ProcessIdentity,
    pub path: PathBuf,
    pub base: u64,
    pub reused: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ExecutionInfo {
    pub id: u64,
    pub target: ProcessIdentity,
    pub kind: ExecutionKind,
    pub state: ExecutionState,
    pub activation: Option<ActivationHandle>,
    pub location: SourceLocation,
    pub source: String,
    pub entry: Option<u64>,
    pub path: Option<PathBuf>,
    pub active: bool,
    pub exit_code: Option<u32>,
    pub error: Option<String>,
    pub library: Option<LibraryInfo>,
}

#[derive(Clone, Debug)]
pub enum ExecutionProgress {
    Running,
    /// A failed operation can still own buffers that must be reclaimed on retry.
    Failed {
        error: String,
        active: bool,
    },
    Completed {
        exit_code: Option<u32>,
        library: Option<LibraryInfo>,
    },
}

#[derive(Clone, Debug)]
pub struct ExportSymbol {
    pub module: String,
    pub name: String,
    pub address: u64,
}

/// Replaceable native side effects. Implementations retain handles and parameter
/// buffers by operation ID until completion, including after a failed wait.
/// The engine registers the complete request before calling `start`.
pub trait AaExecutor: Send + Sync {
    fn start(&self, request: &ExecutionInfo) -> Result<ExecutionProgress>;
    fn poll(&self, id: u64, target: ProcessIdentity) -> Result<ExecutionProgress>;
    fn exports(&self, target: ProcessIdentity) -> Result<Vec<ExportSymbol>>;
    /// Only called after the bound process handle reports termination.
    fn forget_exited(&self, target: ProcessIdentity);
}

/// The original pure-memory engine constructor remains usable without a native backend.
pub struct UnsupportedExecutor;
impl AaExecutor for UnsupportedExecutor {
    fn start(&self, _: &ExecutionInfo) -> Result<ExecutionProgress> {
        Err(invalid("AA native execution requires an injected executor"))
    }
    fn poll(&self, _: u64, _: ProcessIdentity) -> Result<ExecutionProgress> {
        Err(invalid("AA native execution is unavailable"))
    }
    fn exports(&self, _: ProcessIdentity) -> Result<Vec<ExportSymbol>> {
        Ok(Vec::new())
    }
    fn forget_exited(&self, _: ProcessIdentity) {}
}

use ce_core::Cancellation;
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

static NEXT_EXECUTION: AtomicU64 = AtomicU64::new(1);

pub(crate) struct ExecutionLog {
    pub backend: Arc<dyn AaExecutor>,
    records: BTreeMap<u64, ExecutionInfo>,
    libraries: BTreeMap<(u32, u64, u64), LibraryInfo>,
}
impl ExecutionLog {
    pub fn new(backend: Arc<dyn AaExecutor>) -> Self {
        Self {
            backend,
            records: BTreeMap::new(),
            libraries: BTreeMap::new(),
        }
    }
    pub fn start(&mut self, mut record: ExecutionInfo) -> Result<u64> {
        let id = NEXT_EXECUTION.fetch_add(1, Ordering::Relaxed);
        record.id = id;
        record.state = ExecutionState::Pending;
        record.active = false;
        self.records.insert(id, record.clone());
        // The observable request exists before the first backend side effect.
        match self.backend.start(&record) {
            Ok(progress) => {
                self.update(id, progress);
                Ok(id)
            }
            Err(error) => {
                let record = self.records.get_mut(&id).unwrap();
                record.state = ExecutionState::Failed;
                record.error = Some(error.to_string());
                Err(invalid(format!("execution {id}: {error}")))
            }
        }
    }
    fn update(&mut self, id: u64, progress: ExecutionProgress) {
        let record = self.records.get_mut(&id).unwrap();
        match progress {
            ExecutionProgress::Failed { error, active } => {
                record.state = ExecutionState::Failed;
                record.error = Some(error);
                record.active = active;
            }
            ExecutionProgress::Running => {
                record.active = true;
                if record.state == ExecutionState::Pending {
                    record.state = ExecutionState::Running;
                }
            }
            ExecutionProgress::Completed { exit_code, library } => {
                record.active = false;
                record.exit_code = exit_code;
                if record.kind == ExecutionKind::LoadLibrary && library.is_none() {
                    record.state = ExecutionState::Failed;
                    record.error =
                        Some("library loader completed without the requested module".into());
                } else {
                    record.state = ExecutionState::Completed;
                    record.error = None;
                }
                if let Some(library) = library {
                    self.libraries.insert(
                        (library.target.pid, library.target.created, library.base),
                        library.clone(),
                    );
                    record.library = Some(library);
                }
            }
        }
    }
    pub fn poll(&mut self, id: u64) -> Result<ExecutionInfo> {
        let record = self
            .records
            .get(&id)
            .ok_or_else(|| invalid("unknown AA execution ID"))?;
        if record.active {
            match self.backend.poll(id, record.target) {
                Ok(progress) => self.update(id, progress),
                Err(error) => {
                    let record = self.records.get_mut(&id).unwrap();
                    // An observation error does not prove that the thread has stopped.
                    record.error = Some(error.to_string());
                    return Err(invalid(format!("execution {id}: {error}")));
                }
            }
        }
        Ok(self.records[&id].clone())
    }
    pub fn wait(
        &mut self,
        id: u64,
        timeout: Option<Duration>,
        cancel: &Cancellation,
    ) -> Result<ExecutionInfo> {
        let started = Instant::now();
        loop {
            let record = self.poll(id)?;
            if !record.active {
                return if record.state == ExecutionState::Completed {
                    Ok(record)
                } else {
                    Err(invalid(format!(
                        "execution {id}: {}",
                        record.error.as_deref().unwrap_or("not completed")
                    )))
                };
            }
            let interrupted = if let Err(error) = cancel.check() {
                Some((ExecutionState::Cancelled, error.to_string()))
            } else if timeout.is_some_and(|limit| started.elapsed() >= limit) {
                Some((
                    ExecutionState::TimedOut,
                    "wait timed out; thread and resources retained".into(),
                ))
            } else {
                None
            };
            if let Some((state, error)) = interrupted {
                let record = self.records.get_mut(&id).unwrap();
                record.state = state;
                record.error = Some(error.clone());
                return Err(invalid(format!("execution {id}: {error}")));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    pub fn snapshot(&mut self) -> Vec<ExecutionInfo> {
        let ids: Vec<_> = self.records.keys().copied().collect();
        for id in ids {
            let _ = self.poll(id);
        }
        self.records.values().cloned().collect()
    }
    pub fn libraries(&mut self) -> Vec<LibraryInfo> {
        let _ = self.snapshot();
        self.libraries.values().cloned().collect()
    }
    pub fn active(&mut self, threads_only: bool) -> Vec<u64> {
        self.snapshot()
            .into_iter()
            .filter(|r| r.active && (!threads_only || r.kind != ExecutionKind::LoadLibrary))
            .map(|r| r.id)
            .collect()
    }
    pub fn forget_exited(&mut self, target: ProcessIdentity) {
        self.backend.forget_exited(target);
        self.records.retain(|_, record| record.target != target);
        self.libraries.retain(|_, library| library.target != target);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    struct MockExecutor {
        done: AtomicBool,
        fail: AtomicBool,
        starts: AtomicUsize,
    }
    impl AaExecutor for MockExecutor {
        fn start(&self, request: &ExecutionInfo) -> Result<ExecutionProgress> {
            assert_ne!(request.id, 0);
            assert_eq!(request.state, ExecutionState::Pending);
            self.starts.fetch_add(1, Ordering::Relaxed);
            if self.fail.load(Ordering::Relaxed) {
                return Err(invalid("mock start failure"));
            }
            Ok(ExecutionProgress::Running)
        }
        fn poll(&self, _: u64, _: ProcessIdentity) -> Result<ExecutionProgress> {
            Ok(if self.done.load(Ordering::Relaxed) {
                ExecutionProgress::Completed {
                    exit_code: Some(42),
                    library: None,
                }
            } else {
                ExecutionProgress::Running
            })
        }
        fn exports(&self, _: ProcessIdentity) -> Result<Vec<ExportSymbol>> {
            Ok(Vec::new())
        }
        fn forget_exited(&self, _: ProcessIdentity) {}
    }
    fn request() -> ExecutionInfo {
        ExecutionInfo {
            id: 0,
            target: ProcessIdentity {
                pid: 77,
                created: 100,
            },
            kind: ExecutionKind::CreateThread,
            state: ExecutionState::Pending,
            activation: Some(ActivationHandle { session: 1, id: 2 }),
            location: SourceLocation {
                origin: crate::SourceOrigin::default(),
                line: 7,
            },
            source: "createthread(worker)".into(),
            entry: Some(0x10000),
            path: None,
            active: false,
            exit_code: None,
            error: None,
            library: None,
        }
    }
    fn mock() -> Arc<MockExecutor> {
        Arc::new(MockExecutor {
            done: AtomicBool::new(false),
            fail: AtomicBool::new(false),
            starts: AtomicUsize::new(0),
        })
    }
    #[test]
    fn timeout_and_cancellation_retain_the_operation_until_retry_completes() {
        let mock = mock();
        let mut log = ExecutionLog::new(mock.clone());
        let id = log.start(request()).unwrap();
        let cancel = Cancellation::default();
        assert!(log.wait(id, Some(Duration::ZERO), &cancel).is_err());
        let timed_out = log.snapshot().remove(0);
        assert!(timed_out.active);
        assert_eq!(timed_out.state, ExecutionState::TimedOut);
        assert_eq!(timed_out.location.line, 7);
        cancel.cancel();
        assert!(log.wait(id, None, &cancel).is_err());
        assert_eq!(log.snapshot()[0].state, ExecutionState::Cancelled);
        mock.done.store(true, Ordering::Relaxed);
        let completed = log.wait(id, None, &Cancellation::default()).unwrap();
        assert_eq!(completed.state, ExecutionState::Completed);
        assert_eq!(completed.exit_code, Some(42));
        assert!(!completed.active);
        assert_eq!(mock.starts.load(Ordering::Relaxed), 1);
    }
    #[test]
    fn failed_start_with_pending_cleanup_stays_queryable_until_resources_are_released() {
        struct Cleanup(AtomicBool);
        impl AaExecutor for Cleanup {
            fn start(&self, _: &ExecutionInfo) -> Result<ExecutionProgress> {
                Ok(ExecutionProgress::Failed {
                    error: "start failed; buffer retained".into(),
                    active: true,
                })
            }
            fn poll(&self, _: u64, _: ProcessIdentity) -> Result<ExecutionProgress> {
                Ok(ExecutionProgress::Failed {
                    error: "start failed".into(),
                    active: !self.0.load(Ordering::Relaxed),
                })
            }
            fn exports(&self, _: ProcessIdentity) -> Result<Vec<ExportSymbol>> {
                Ok(Vec::new())
            }
            fn forget_exited(&self, _: ProcessIdentity) {}
        }
        let backend = Arc::new(Cleanup(AtomicBool::new(false)));
        let mut log = ExecutionLog::new(backend.clone());
        let id = log.start(request()).unwrap();
        assert!(
            log.wait(id, Some(Duration::ZERO), &Cancellation::default())
                .is_err()
        );
        assert!(log.snapshot()[0].active);
        backend.0.store(true, Ordering::Relaxed);
        assert!(log.wait(id, None, &Cancellation::default()).is_err());
        assert!(!log.snapshot()[0].active);
        assert_eq!(log.snapshot()[0].state, ExecutionState::Failed);
    }
    #[test]
    fn failed_start_and_target_exit_remain_observable_without_replaying_start() {
        let mock = mock();
        mock.fail.store(true, Ordering::Relaxed);
        let mut log = ExecutionLog::new(mock.clone());
        assert!(log.start(request()).is_err());
        let records = log.snapshot();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].state, ExecutionState::Failed);
        assert!(
            records[0]
                .error
                .as_deref()
                .unwrap()
                .contains("mock start failure")
        );
        assert!(
            log.wait(records[0].id, None, &Cancellation::default())
                .is_err()
        );
        assert_eq!(mock.starts.load(Ordering::Relaxed), 1);
        log.forget_exited(records[0].target);
        assert!(log.snapshot().is_empty());
    }
}
