use super::*;
use crate::{ExecutionInfo, ExecutionKind, ExecutionSource, ExecutionState, LibraryInfo};
use std::{path::PathBuf, time::Duration};

impl Engine {
    pub(super) fn export_namespace(&self) -> AaResult<ExportNamespace> {
        Ok(ExportNamespace::new(
            self.executions
                .backend
                .exports(self.identity()?)
                .map_err(|e| diag(1, e))?,
        ))
    }
    pub fn load_library(
        &mut self,
        path: PathBuf,
        source: ExecutionSource,
        activation: Option<ActivationHandle>,
        cancel: &Cancellation,
    ) -> AaResult<ExecutionInfo> {
        if self.memory.pointer_width() != 8 {
            return Err(diag(1, "loadlibrary requires a native x64 target"));
        }
        if let Some(handle) = activation {
            self.validate_handle(handle)?;
        }
        cancel.check().map_err(|e| diag(1, e))?;
        let target = self.identity()?;
        let id = self
            .executions
            .start(ExecutionInfo {
                id: 0,
                target,
                kind: ExecutionKind::LoadLibrary,
                state: ExecutionState::Pending,
                activation,
                location: source.location,
                source: source.source,
                entry: None,
                path: Some(path),
                active: false,
                exit_code: None,
                error: None,
                library: None,
            })
            .map_err(|e| diag(1, e))?;
        let result = self
            .executions
            .wait(id, Some(Duration::from_secs(30)), cancel)
            .map_err(|e| diag(1, e))?;
        // Both module enumeration and export resolution now observe the loaded image.
        self.export_namespace()?;
        Ok(result)
    }
    pub fn aa_executions(&mut self) -> AaResult<Vec<ExecutionInfo>> {
        if !self.memory.is_alive() {
            let targets: Vec<_> = self
                .executions
                .snapshot()
                .into_iter()
                .map(|r| r.target)
                .collect();
            for target in targets {
                self.executions.forget_exited(target);
            }
        }
        Ok(self.executions.snapshot())
    }
    pub fn aa_libraries(&mut self) -> AaResult<Vec<LibraryInfo>> {
        self.aa_executions()?;
        Ok(self.executions.libraries())
    }
    /// Explicit waits default to 30 seconds; zero means an unlimited cancellable wait.
    pub fn aa_wait(
        &mut self,
        id: u64,
        timeout_ms: Option<u64>,
        cancel: &Cancellation,
    ) -> AaResult<ExecutionInfo> {
        let record = self
            .aa_executions()?
            .into_iter()
            .find(|r| r.id == id)
            .ok_or_else(|| diag(1, "unknown AA execution ID"))?;
        if self.identity()? != record.target {
            return Err(diag(1, "AA execution target identity changed"));
        }
        let timeout = timeout_ms.unwrap_or(30_000);
        self.executions
            .wait(
                id,
                (timeout != 0).then(|| Duration::from_millis(timeout)),
                cancel,
            )
            .map_err(|e| diag(1, e))
    }
    pub fn active_executions(&mut self, threads_only: bool) -> AaResult<Vec<u64>> {
        self.aa_executions()?;
        Ok(self.executions.active(threads_only))
    }
}
