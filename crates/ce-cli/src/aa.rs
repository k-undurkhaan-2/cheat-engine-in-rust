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
    /// Keep the activation alive until Ctrl+C, then disable and release its resources.
    Run {
        file: PathBuf,
    },
}
pub(crate) fn execute(session: &mut Session, action: Action) -> Result<Value> {
    if session.job.is_some() {
        return Err(invalid("wait for the current job before changing AA state"));
    }
    let context = session.context()?;
    let lua = session.lua.clone().ok_or_else(|| invalid("attach first"))?;
    context.cancel.reset();
    match action {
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
            lua.lock()
                .map_err(|_| invalid("Lua lock"))?
                .aa_check(&std::fs::read_to_string(file)?)?;
            Ok(json!({"valid":true,"lua_blocks_executed":true}))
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
                .aa_enable(&std::fs::read_to_string(file)?)?;
            Ok(json!({"activation":handle}))
        }
        Action::Run { file } => {
            let handle = lua
                .lock()
                .map_err(|_| invalid("Lua lock"))?
                .aa_enable(&std::fs::read_to_string(file)?)?;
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
