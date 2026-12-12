//! AA operations keep their own process/thread handles and loader buffers.
//! Loaded modules always remain owned by the target process; no FreeLibrary path.
use crate::remote::{Handle, Module, Remote};
use ce_aa::{
    AaExecutor, ExecutionInfo, ExecutionKind, ExecutionProgress, ExportSymbol, LibraryInfo,
};
use ce_core::{ProcessIdentity, Result, invalid};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Mutex,
};

#[derive(Default)]
pub struct NativeAaExecutor {
    state: Mutex<State>,
}
#[derive(Default)]
struct State {
    operations: BTreeMap<u64, Operation>,
    libraries: BTreeMap<(u32, u64, String), LibraryInfo>,
}
struct Operation {
    target: ProcessIdentity,
    remote: Remote,
    thread: Option<Handle>,
    path: Option<PathBuf>,
    completed: Option<ExecutionProgress>,
    failure: Option<String>,
}
fn path_key(path: &Path) -> String {
    std::fs::canonicalize(path)
        .unwrap_or_else(|_| path.to_owned())
        .to_string_lossy()
        .to_ascii_lowercase()
}
fn library_key(target: ProcessIdentity, path: &Path) -> (u32, u64, String) {
    (target.pid, target.created, path_key(path))
}
fn loaded(remote: &Remote, path: &Path) -> Result<Option<Module>> {
    let key = path_key(path);
    Ok(remote
        .modules()?
        .into_iter()
        .find(|module| path_key(&module.path) == key))
}
fn verify(remote: &Remote, target: ProcessIdentity) -> Result<()> {
    if !remote.alive() {
        return Err(ce_core::Error::ProcessExited);
    }
    if remote.identity()? != target {
        return Err(invalid("AA target creation identity changed"));
    }
    Ok(())
}
impl AaExecutor for NativeAaExecutor {
    fn start(&self, request: &ExecutionInfo) -> Result<ExecutionProgress> {
        let mut state = self.state.lock().map_err(|_| invalid("AA native lock"))?;
        if state.operations.contains_key(&request.id) {
            return Err(invalid("duplicate AA execution ID"));
        }
        // Creating this separate handle is the first request for thread creation rights.
        let remote = Remote::open(request.target.pid)?;
        verify(&remote, request.target)?;
        state.operations.insert(
            request.id,
            Operation {
                target: request.target,
                remote,
                thread: None,
                path: request.path.clone(),
                completed: None,
                failure: None,
            },
        );
        let operation = state.operations.get_mut(&request.id).unwrap();
        let result = (|| {
            let (entry, argument) = if request.kind == ExecutionKind::LoadLibrary {
                let path = request
                    .path
                    .as_ref()
                    .ok_or_else(|| invalid("missing AA library path"))?;
                if let Some(module) = loaded(&operation.remote, path)? {
                    return Ok(ExecutionProgress::Completed {
                        exit_code: None,
                        library: Some(LibraryInfo {
                            target: request.target,
                            path: path.clone(),
                            base: module.base,
                            reused: true,
                        }),
                    });
                }
                let entry = operation.remote.resolve("kernel32.dll", "LoadLibraryW")?;
                use std::os::windows::ffi::OsStrExt;
                let mut path_bytes: Vec<u8> = path
                    .as_os_str()
                    .encode_wide()
                    .chain(Some(0))
                    .flat_map(u16::to_le_bytes)
                    .collect();
                if path_bytes[..path_bytes.len() - 2]
                    .as_chunks::<2>()
                    .0
                    .contains(&[0, 0])
                {
                    return Err(invalid("library path contains NUL"));
                }
                let argument = operation.remote.allocate(&path_bytes)?;
                path_bytes.clear();
                (entry, argument)
            } else {
                (
                    request
                        .entry
                        .ok_or_else(|| invalid("missing AA thread entry"))?,
                    0,
                )
            };
            verify(&operation.remote, request.target)?;
            operation.thread = Some(operation.remote.begin_thread(entry, argument)?);
            Ok(ExecutionProgress::Running)
        })();
        match result {
            Ok(progress) => {
                if let ExecutionProgress::Completed { library, .. } = &progress {
                    operation.completed = Some(progress.clone());
                    if let Some(library) = library {
                        state
                            .libraries
                            .insert(library_key(library.target, &library.path), library.clone());
                    }
                }
                Ok(progress)
            }
            Err(error) => {
                // No thread was started on this path, so parameter buffers can be released.
                match operation.remote.release() {
                    Ok(_) => Err(error),
                    Err(cleanup) => {
                        let message = format!("{error}; loader buffer cleanup failed: {cleanup}");
                        operation.failure = Some(message.clone());
                        Ok(ExecutionProgress::Failed {
                            error: message,
                            active: true,
                        })
                    }
                }
            }
        }
    }
    fn poll(&self, id: u64, target: ProcessIdentity) -> Result<ExecutionProgress> {
        let mut state = self.state.lock().map_err(|_| invalid("AA native lock"))?;
        let operation = state
            .operations
            .get_mut(&id)
            .ok_or_else(|| invalid("unknown AA native operation"))?;
        if operation.target != target {
            return Err(invalid("AA execution target mismatch"));
        }
        verify(&operation.remote, target)?;
        if let Some(progress) = &operation.completed {
            return Ok(progress.clone());
        }
        if let Some(error) = &operation.failure {
            let active = operation.remote.release().is_err();
            return Ok(ExecutionProgress::Failed {
                error: error.clone(),
                active,
            });
        }
        let thread = operation
            .thread
            .as_ref()
            .ok_or_else(|| invalid("AA operation did not start a thread"))?;
        if !operation.remote.completed(thread)? {
            return Ok(ExecutionProgress::Running);
        }
        let exit_code = operation.remote.exit_code(thread)?;
        // DWORD exit codes truncate x64 module bases. Only module enumeration proves loading.
        let library = if let Some(path) = &operation.path {
            loaded(&operation.remote, path)?.map(|module| LibraryInfo {
                target,
                path: path.clone(),
                base: module.base,
                reused: false,
            })
        } else {
            None
        };
        operation.remote.release()?;
        operation.thread.take();
        let progress = ExecutionProgress::Completed {
            exit_code: Some(exit_code),
            library: library.clone(),
        };
        operation.completed = Some(progress.clone());
        if let Some(library) = library {
            state
                .libraries
                .insert(library_key(target, &library.path), library);
        }
        Ok(progress)
    }
    fn exports(&self, target: ProcessIdentity) -> Result<Vec<ExportSymbol>> {
        let state = self.state.lock().map_err(|_| invalid("AA native lock"))?;
        let Some(operation) = state
            .operations
            .values()
            .find(|operation| operation.target == target)
        else {
            return Ok(Vec::new());
        };
        verify(&operation.remote, target)?;
        let mut symbols = Vec::new();
        for module in operation.remote.modules()? {
            if state
                .libraries
                .get(&library_key(target, &module.path))
                .is_none_or(|library| library.target != target)
            {
                continue;
            }
            symbols.extend(operation.remote.named_exports(&module)?.into_iter().map(
                |(name, address)| ExportSymbol {
                    module: module.name.clone(),
                    name,
                    address,
                },
            ));
        }
        Ok(symbols)
    }
    fn forget_exited(&self, target: ProcessIdentity) {
        if let Ok(mut state) = self.state.lock() {
            // Recheck the retained process handles; never act on a PID reopened after exit.
            if state
                .operations
                .values()
                .any(|operation| operation.target == target && operation.remote.alive())
            {
                return;
            }
            state
                .operations
                .retain(|_, operation| operation.target != target);
            state
                .libraries
                .retain(|_, library| library.target != target);
        }
    }
}
