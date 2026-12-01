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
            NativeContext::default(),
            options,
        ),
    };
    if options.timeout_ms == 0 {
        return Err(invalid("timeout must be positive"));
    }
    invocation.validate()?;
    let dll = ce_native::validate_dll(&dll)?;
    session.start_native_job(options.background, context, move |context| {
        let host = std::env::current_exe()?.with_file_name("cer-script-host.exe");
        Ok(json!(ce_native::execute_dll(
            &host,
            &dll,
            invocation,
            context,
            options.mode,
            Duration::from_millis(options.timeout_ms)
        )?))
    })
}
