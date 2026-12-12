use super::*;

#[derive(Subcommand)]
pub(crate) enum Action {
    Check {
        file: PathBuf,
    },
    Enable {
        file: PathBuf,
    },
    Disable {
        id: u64,
    },
    List,
    /// Inspect native AA operation records, including failed or interrupted waits.
    Executions,
    /// Wait for an existing operation; zero milliseconds means no deadline.
    Wait {
        execution_id: u64,
        #[arg(long)]
        timeout_ms: Option<u64>,
    },
    /// Inspect libraries retained by the target process.
    Libraries,
    /// Inspect or clear session-owned shared allocations.
    Globals {
        #[command(subcommand)]
        action: Option<GlobalAction>,
    },
    /// Keep the activation alive until Ctrl+C, then disable and release its resources.
    Run {
        file: PathBuf,
    },
}
#[derive(Subcommand)]
pub(crate) enum GlobalAction {
    Clear,
}
pub(crate) fn execute(session: &mut Session, action: Action) -> Result<Value> {
    if session.job.is_some() {
        return Err(invalid("wait for the current job before changing AA state"));
    }
    let context = session.context()?;
    let lua = session.lua.clone().ok_or_else(|| invalid("attach first"))?;
    context.cancel.reset();
    match action {
        Action::Executions => Ok(json!(
            lua.lock()
                .map_err(|_| invalid("Lua lock"))?
                .aa_executions()?
        )),
        Action::Libraries => Ok(json!(
            lua.lock()
                .map_err(|_| invalid("Lua lock"))?
                .aa_libraries()?
        )),
        Action::Wait {
            execution_id,
            timeout_ms,
        } => Ok(json!(
            lua.lock()
                .map_err(|_| invalid("Lua lock"))?
                .aa_wait(execution_id, timeout_ms)?
        )),
        Action::Globals { action } => {
            let mut runtime = lua.lock().map_err(|_| invalid("Lua lock"))?;
            if matches!(action, Some(GlobalAction::Clear)) {
                runtime.aa_clear_globals()?;
            }
            Ok(json!(runtime.aa_globals()?))
        }
        Action::List => Ok(json!(
            lua.lock().map_err(|_| invalid("Lua lock"))?.aa_list()?
        )),
        Action::Disable { id } => {
            lua.lock()
                .map_err(|_| invalid("Lua lock"))?
                .aa_disable(id)?;
            Ok(json!({"disabled":id}))
        }
        Action::Check { file } => {
            let mut runtime = lua.lock().map_err(|_| invalid("Lua lock"))?;
            let before: std::collections::BTreeSet<_> =
                runtime.aa_executions()?.into_iter().map(|r| r.id).collect();
            runtime.aa_check_with_origin(
                &std::fs::read_to_string(&file)?,
                ce_lua::SourceOrigin::file(file),
            )?;
            let libraries: Vec<_> = runtime
                .aa_executions()?
                .into_iter()
                .filter(|r| !before.contains(&r.id) && r.path.is_some())
                .collect();
            Ok(json!({"valid":true,"lua_blocks_executed":true,"library_executions":libraries}))
        }
        Action::Enable { file } => {
            if !session.persistent {
                return Err(invalid(
                    "aa enable requires a REPL or command-file session; use aa run for a foreground activation",
                ));
            }
            let handle = lua
                .lock()
                .map_err(|_| invalid("Lua lock"))?
                .aa_enable_with_origin(
                    &std::fs::read_to_string(&file)?,
                    ce_lua::SourceOrigin::file(file),
                )?;
            Ok(json!({"activation":handle}))
        }
        Action::Run { file } => {
            let handle = lua
                .lock()
                .map_err(|_| invalid("Lua lock"))?
                .aa_enable_with_origin(
                    &std::fs::read_to_string(&file)?,
                    ce_lua::SourceOrigin::file(file),
                )?;
            eprintln!(
                "AA activation {} enabled; press Ctrl+C to disable",
                handle.id
            );
            while !context.cancel.is_cancelled() && context.memory.is_alive() {
                std::thread::sleep(Duration::from_millis(30));
            }
            lua.lock()
                .map_err(|_| invalid("Lua lock"))?
                .aa_disable(handle.id)?;
            Ok(json!({"activation":handle,"disabled":true}))
        }
    }
}
