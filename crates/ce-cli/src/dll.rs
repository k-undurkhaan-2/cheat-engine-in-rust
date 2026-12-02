use crate::{Result, Session, Value, invalid, json};
use ce_native::{CallSpec, DllInvocation, DllMode, NativeContext};
use clap::{Args, Subcommand};
use std::{path::PathBuf, time::Duration};

#[derive(Args)]
pub struct Options {
    #[arg(long, default_value = "isolated")]
    mode: DllMode,
    #[arg(long, default_value_t = 30000)]
    timeout_ms: u64,
    #[arg(long)]
    background: bool,
}
#[derive(Subcommand)]
pub enum Action {
    /// Inspect PE metadata without loading native code.
    Inspect {
        dll: PathBuf,
    },
    /// Keep a DLL loaded for repeated calls in this CLI session.
    Load {
        dll: PathBuf,
        #[command(flatten)]
        options: Options,
    },
    /// Call a module previously returned by dll load.
    Invoke {
        id: u64,
        #[arg(long,conflicts_with_all=["entry","spec"])]
        cer: bool,
        #[arg(long, requires = "spec")]
        entry: Option<String>,
        #[arg(long, requires = "entry")]
        spec: Option<PathBuf>,
        #[arg(long, default_value_t = 30000)]
        timeout_ms: u64,
        #[arg(long)]
        background: bool,
    },
    List,
    Unload {
        id: u64,
        #[arg(long, default_value_t = 30000)]
        timeout_ms: u64,
    },
    /// Wait for a timed-out injected request without replaying it.
    Wait {
        id: u64,
        #[arg(long, default_value_t = 30000)]
        timeout_ms: u64,
    },
    /// Run a precompiled CER ABI V1/V2/V3 script against the attached process.
    Run {
        dll: PathBuf,
        #[command(flatten)]
        options: Options,
    },
    /// Call an exact C export using a versioned JSON prototype; no attachment needed.
    Call {
        dll: PathBuf,
        #[arg(long)]
        entry: String,
        #[arg(long)]
        spec: PathBuf,
        #[command(flatten)]
        options: Options,
    },
}
pub fn execute(session: &mut Session, action: Action) -> Result<Value> {
    match action {
        Action::Inspect { dll } => return Ok(json!(ce_native::inspect_dll(&dll)?)),
        Action::List => return Ok(json!(session.dlls.list()?)),
        Action::Unload { id, timeout_ms } => {
            session.dlls.unload(id, timeout(timeout_ms)?)?;
            return Ok(json!({"unloaded":id}));
        }
        Action::Wait { id, timeout_ms } => {
            return Ok(
                json!({"module_id":id,"invocation":session.dlls.wait(id,timeout(timeout_ms)?)?}),
            );
        }
        Action::Load { dll, options } => {
            let duration = timeout(options.timeout_ms)?;
            let context = if options.mode == DllMode::Injected {
                NativeContext::from_script(session.context()?)
            } else {
                session
                    .context
                    .clone()
                    .map(NativeContext::from_script)
                    .unwrap_or_default()
            };
            let registry = session.dlls.clone();
            return session.start_native_job(options.background, context, move |context| {
                Ok(json!(registry.load(
                    &host()?,
                    &dll,
                    options.mode,
                    context,
                    duration
                )?))
            });
        }
        Action::Invoke {
            id,
            cer,
            entry,
            spec,
            timeout_ms,
            background,
        } => {
            let invocation = if cer {
                DllInvocation::Cer
            } else {
                DllInvocation::Export {
                    entry: entry
                        .ok_or_else(|| invalid("invoke requires --cer or --entry and --spec"))?,
                    spec: CallSpec::load(&spec.ok_or_else(|| invalid("missing --spec"))?)?,
                }
            };
            let context = if cer {
                NativeContext::from_script(session.context()?)
            } else {
                session
                    .context
                    .clone()
                    .map(NativeContext::from_script)
                    .unwrap_or_default()
            };
            let registry = session.dlls.clone();
            let duration = timeout(timeout_ms)?;
            return session.start_native_job(background,context,move |context|Ok(json!({"module_id":id,"invocation":registry.invoke(id,invocation,context,duration)?})));
        }
        _ => (),
    }
    let (dll, invocation, context, options) = match action {
        Action::Run { dll, options } => (
            dll,
            DllInvocation::Cer,
            NativeContext::from_script(session.context()?),
            options,
        ),
        Action::Call {
            dll,
            entry,
            spec,
            options,
        } => (
            dll,
            DllInvocation::Export {
                entry,
                spec: CallSpec::load(&spec)?,
            },
            if options.mode == DllMode::Injected {
                NativeContext::from_script(session.context()?)
            } else {
                NativeContext::default()
            },
            options,
        ),
        _ => unreachable!(),
    };
    if options.timeout_ms == 0 {
        return Err(invalid("timeout must be positive"));
    }
    invocation.validate()?;
    let dll = ce_native::validate_dll(&dll)?;
    let registry = session.dlls.clone();
    session.start_native_job(options.background, context, move |context| {
        let host = std::env::current_exe()?.with_file_name("cer-script-host.exe");
        Ok(json!(registry.execute_once(
            &host,
            &dll,
            invocation,
            context,
            options.mode,
            Duration::from_millis(options.timeout_ms)
        )?))
    })
}
fn host() -> Result<PathBuf> {
    Ok(std::env::current_exe()?.with_file_name("cer-script-host.exe"))
}
fn timeout(ms: u64) -> Result<Duration> {
    if ms == 0 {
        Err(invalid("timeout must be positive"))
    } else {
        Ok(Duration::from_millis(ms))
    }
}
