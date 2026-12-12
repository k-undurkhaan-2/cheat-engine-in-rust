use super::*;
use crate::{ExecutionInfo, ExecutionKind, ExecutionState, SourceLocation, SourceOrigin};

impl Engine {
    pub(super) fn start_thread(
        &mut self,
        record: &mut Activation,
        thread: &ThreadCall,
        source: &PreparedScript,
        cancel: &Cancellation,
    ) -> AaResult<u64> {
        cancel.check().map_err(|e| diag(thread.line, e))?;
        if self.identity()? != record.info.target {
            return Err(diag(
                thread.line,
                "AA thread target creation identity changed",
            ));
        }
        let id = self
            .executions
            .start(ExecutionInfo {
                id: 0,
                target: record.info.target,
                kind: match thread.mode {
                    ThreadMode::Async => ExecutionKind::CreateThread,
                    ThreadMode::Wait { .. } => ExecutionKind::CreateThreadAndWait,
                },
                state: ExecutionState::Pending,
                activation: Some(record.info.handle),
                location: source
                    .locations
                    .get(thread.line.saturating_sub(1))
                    .cloned()
                    .unwrap_or(SourceLocation {
                        origin: SourceOrigin::default(),
                        line: thread.line,
                    }),
                source: record.info.source.clone(),
                entry: Some(thread.address),
                path: None,
                active: false,
                exit_code: None,
                error: None,
                library: None,
            })
            .map_err(|e| diag(thread.line, e))?;
        record.threads_started = true;
        record.stop_opportunity = true;
        let status = self.executions.poll(id).map_err(|e| diag(thread.line, e))?;
        if status.state == ExecutionState::Failed {
            return Err(diag(
                thread.line,
                status
                    .error
                    .unwrap_or_else(|| "AA thread start failed".into()),
            ));
        }
        Ok(id)
    }
}
