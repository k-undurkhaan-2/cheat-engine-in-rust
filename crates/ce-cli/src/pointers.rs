use ce_core::*;
use clap::{Args, Subcommand};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{Arc, atomic::Ordering},
};

#[derive(Args, Default)]
pub struct InputArgs {
    #[arg(long, conflicts_with = "snapshot")]
    map: Option<PathBuf>,
    #[arg(long)]
    snapshot: Option<PathBuf>,
    #[arg(long, default_value_t = 0)]
    frame: u64,
    #[arg(long)]
    start: Option<String>,
    #[arg(long)]
    end: Option<String>,
    #[arg(long)]
    module: Option<String>,
    #[arg(long)]
    alignment: Option<usize>,
    #[arg(long)]
    address_suffix: Option<String>,
    #[arg(long)]
    writable: Option<bool>,
    #[arg(long)]
    executable: Option<bool>,
    #[arg(long)]
    copy_on_write: Option<bool>,
    #[arg(long, default_value_t = 4)]
    workers: usize,
    #[arg(long, default_value_t = 256)]
    memory_mib: usize,
    #[arg(long, default_value_t = 1048576)]
    chunk_size: usize,
}
fn address(ctx: Option<&ScriptContext>, text: &str) -> Result<u64> {
    if let Some(ctx) = ctx {
        ctx.resolve(text)
    } else {
        u64::from_str_radix(
            text.strip_prefix("0x")
                .or_else(|| text.strip_prefix("0X"))
                .unwrap_or(text),
            16,
        )
        .map_err(|_| invalid("offline addresses must be hexadecimal literals"))
    }
}
impl InputArgs {
    fn input(self, ctx: Option<&ScriptContext>) -> Result<PointerInput> {
        Ok(PointerInput {
            map: self.map,
            snapshot: self.snapshot,
            frame: self.frame,
            options: ScanOptions {
                start: self
                    .start
                    .map(|s| address(ctx, &s))
                    .transpose()?
                    .unwrap_or(0),
                end: self
                    .end
                    .map(|s| address(ctx, &s))
                    .transpose()?
                    .unwrap_or(u64::MAX),
                module: self.module,
                alignment: self.alignment,
                address_suffix: self.address_suffix,
                writable: self.writable,
                executable: self.executable,
                copy_on_write: self.copy_on_write,
                workers: self.workers,
                memory_budget: self
                    .memory_mib
                    .checked_mul(1024 * 1024)
                    .ok_or_else(|| invalid("memory budget overflow"))?,
                chunk_size: self.chunk_size,
                ..Default::default()
            },
        })
    }
}
#[derive(Args)]
pub struct SearchArgs {
    target: String,
    output: PathBuf,
    #[command(flatten)]
    input: InputArgs,
    #[arg(long, default_value_t = 5)]
    max_depth: usize,
    #[arg(long, default_value_t = 0, allow_hyphen_values = true)]
    min_offset: i64,
    #[arg(long, default_value_t = 2048, allow_hyphen_values = true)]
    max_offset: i64,
    #[arg(long)]
    max_results: Option<u64>,
    #[arg(long)]
    no_module_roots: bool,
    #[arg(long)]
    no_absolute_roots: bool,
    #[arg(long = "root-module")]
    root_modules: Vec<String>,
    #[arg(long)]
    absolute_start: Option<String>,
    #[arg(long)]
    absolute_end: Option<String>,
    #[arg(long)]
    background: bool,
}
impl SearchArgs {
    fn request(
        self,
        ctx: Option<&ScriptContext>,
    ) -> Result<(PointerInput, PointerScanRequest, bool)> {
        let input = self.input.input(ctx)?;
        let request = PointerScanRequest {
            output: self.output,
            target: address(ctx, &self.target)?,
            max_depth: self.max_depth,
            min_offset: self.min_offset,
            max_offset: self.max_offset,
            alignment: input.options.alignment,
            module_roots: !self.no_module_roots,
            absolute_roots: !self.no_absolute_roots,
            root_modules: self.root_modules,
            absolute_start: self
                .absolute_start
                .map(|s| address(ctx, &s))
                .transpose()?
                .unwrap_or(0),
            absolute_end: self
                .absolute_end
                .map(|s| address(ctx, &s))
                .transpose()?
                .unwrap_or(u64::MAX),
            max_results: self.max_results,
            memory_budget: input.options.memory_budget,
        };
        Ok((input, request, self.background))
    }
}
#[derive(Subcommand)]
pub enum Action {
    Map {
        output: PathBuf,
        #[command(flatten)]
        input: Box<InputArgs>,
        #[arg(long)]
        background: bool,
    },
    Scan(Box<SearchArgs>),
    Rescan {
        previous: PathBuf,
        #[command(flatten)]
        search: Box<SearchArgs>,
    },
    Info {
        directory: PathBuf,
    },
    Verify {
        directory: PathBuf,
    },
    Results {
        directory: PathBuf,
        #[arg(long, default_value_t = 0)]
        offset: u64,
        #[arg(long, default_value_t = 100)]
        limit: usize,
    },
    Export {
        directory: PathBuf,
        output: PathBuf,
        #[arg(long, default_value = "jsonl")]
        format: String,
        #[arg(long, default_value_t = 0)]
        offset: u64,
        #[arg(long)]
        limit: Option<u64>,
        #[arg(long = "type")]
        value_type: Option<ValueType>,
    },
    AddToTable {
        directory: PathBuf,
        #[arg(long, default_value_t = 0)]
        offset: u64,
        #[arg(long, default_value_t = 100)]
        limit: usize,
        #[arg(long = "type")]
        value_type: ValueType,
        #[arg(long)]
        parent: Option<u32>,
    },
}
pub fn execute(session: &mut super::Session, action: Action) -> Result<Value> {
    let ctx = session.context.as_ref();
    let mut background = false;
    let command = match action {
        Action::Map {
            output,
            input,
            background: bg,
        } => {
            background = bg;
            PointerCommand::Map {
                output,
                input: input.input(ctx)?,
            }
        }
        Action::Scan(args) => {
            let (input, request, bg) = args.request(ctx)?;
            background = bg;
            PointerCommand::Scan { input, request }
        }
        Action::Rescan { previous, search } => {
            let (input, request, bg) = search.request(ctx)?;
            background = bg;
            PointerCommand::Rescan {
                previous,
                input,
                request,
            }
        }
        Action::Info { directory } => PointerCommand::Info { directory },
        Action::Verify { directory } => PointerCommand::Verify { directory },
        Action::Results {
            directory,
            offset,
            limit,
        } => PointerCommand::Results {
            directory,
            offset,
            limit,
        },
        Action::Export {
            directory,
            output,
            format,
            offset,
            limit,
            value_type,
        } => PointerCommand::Export {
            directory,
            output,
            format,
            offset,
            limit,
            value_type,
        },
        Action::AddToTable {
            directory,
            offset,
            limit,
            value_type,
            parent,
        } => PointerCommand::AddToTable {
            directory,
            offset,
            limit,
            value_type,
            parent,
        },
    };
    let progress = Arc::new(PointerProgress::default());
    if matches!(
        command,
        PointerCommand::Info { .. }
            | PointerCommand::Results { .. }
            | PointerCommand::AddToTable { .. }
    ) {
        return execute_pointer_command(
            ctx,
            command,
            &ctx.map_or_else(Cancellation::default, |c| c.cancel.clone()),
            &progress,
        );
    }
    if session
        .job
        .as_ref()
        .is_some_and(|j| !j.handle.is_finished())
    {
        return Err(invalid("a job is running; use wait or stop first"));
    }
    if session.job.is_some() {
        session.finish()?;
    }
    let ctx = session.context.clone();
    let cancel = ctx
        .as_ref()
        .map_or_else(Cancellation::default, |c| c.cancel.clone());
    cancel.reset();
    *session
        .interrupt
        .lock()
        .map_err(|_| invalid("interrupt lock"))? = Some(cancel.clone());
    let worker_cancel = cancel.clone();
    let worker_progress = progress.clone();
    session.job = Some(super::Job {
        cancel,
        snapshot_progress: None,
        pointer_progress: Some(progress),
        handle: std::thread::spawn(move || {
            Ok(
                json!({"result":execute_pointer_command(ctx.as_ref(), command, &worker_cancel, &worker_progress)?}),
            )
        }),
    });
    if background || session.interactive {
        Ok(json!({"running":true}))
    } else {
        session.finish()
    }
}
pub fn progress(job: Option<&super::Job>) -> Value {
    job.and_then(|j| j.pointer_progress.as_ref()).map_or(Value::Null, |p| json!({"bytes":p.bytes.load(Ordering::Relaxed),"records":p.records.load(Ordering::Relaxed),"visited":p.visited.load(Ordering::Relaxed)}))
}
