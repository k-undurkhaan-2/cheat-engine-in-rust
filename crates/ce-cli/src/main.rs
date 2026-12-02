mod aa;
mod benchmark;
mod dll;
mod lua_backend;
mod pointers;
mod snapshots;
use ce_core::*;
use ce_lua::LuaRuntime;
use clap::{Parser, Subcommand, error::ErrorKind};
use serde_json::{Value, json};
use std::{
    io::{BufRead, Write},
    path::PathBuf,
    sync::{Arc, Mutex},
    thread::JoinHandle,
    time::{Duration, Instant},
};

#[derive(Parser)]
#[command(
    name = "cer",
    version,
    about = "Windows process memory scanner and script host"
)]
struct Args {
    #[arg(long, global = true, value_parser = ["5.3", "5.4"])]
    lua_version: Option<String>,
    #[arg(long, global = true, hide = true)]
    lua_dispatched: Option<String>,
    #[arg(long)]
    pid: Option<u32>,
    #[arg(long)]
    json: bool,
    #[arg(long)]
    commands: Option<PathBuf>,
    #[command(subcommand)]
    command: Option<Action>,
}
#[derive(Subcommand)]
enum Action {
    Aa {
        #[command(subcommand)]
        action: aa::Action,
    },
    Pointer {
        #[command(subcommand)]
        action: pointers::Action,
    },
    /// Show the selected Lua backend without attaching to a process.
    Runtime,
    Snapshot {
        #[command(subcommand)]
        action: snapshots::Action,
    },
    Processes,
    Modules,
    Regions,
    Attach {
        pid: u32,
    },
    Detach,
    Read {
        address: String,
        ty: ValueType,
        #[arg(long, default_value_t = 64)]
        length: usize,
    },
    Write {
        address: String,
        ty: ValueType,
        value: String,
        #[arg(long)]
        verify: bool,
    },
    Scan {
        ty: ValueType,
        value: Option<String>,
        #[arg(long, default_value = "exact")]
        mode: ScanMode,
        #[arg(long)]
        upper: Option<String>,
        #[arg(long, default_value = "0")]
        start: String,
        #[arg(long)]
        end: Option<String>,
        #[arg(long)]
        module: Option<String>,
        #[arg(long)]
        alignment: Option<usize>,
        #[arg(long)]
        address_suffix: Option<String>,
        #[arg(long)]
        workers: Option<usize>,
        #[arg(long, default_value_t = 256)]
        memory_mib: usize,
        #[arg(long, default_value_t = 0.0)]
        epsilon: f64,
        #[arg(long)]
        writable: Option<bool>,
        #[arg(long)]
        executable: Option<bool>,
        #[arg(long)]
        copy_on_write: Option<bool>,
        #[arg(long)]
        kind: Option<String>,
        #[arg(long, default_value = "native")]
        rounding: FloatMatchMode,
    },
    Next {
        #[arg(long, default_value = "native")]
        rounding: FloatMatchMode,
        value: Option<String>,
        #[arg(long, default_value = "exact")]
        mode: ScanMode,
        #[arg(long)]
        upper: Option<String>,
        #[arg(long, default_value_t = 0.0)]
        epsilon: f64,
    },
    Results {
        #[arg(long, default_value_t = 0)]
        offset: u64,
        #[arg(long, default_value_t = 100)]
        limit: usize,
    },
    Freeze {
        id: u32,
        address: String,
        ty: ValueType,
        value: String,
        #[arg(long, default_value_t = 100)]
        interval_ms: u64,
    },
    Unfreeze {
        id: u32,
    },
    Freezes,
    Table {
        #[command(subcommand)]
        action: TableAction,
    },
    Lua {
        file: PathBuf,
        #[arg(long)]
        background: bool,
    },
    Cpp {
        file: PathBuf,
        #[arg(long, default_value = "isolated")]
        mode: String,
        #[arg(long, default_value = "debug")]
        profile: ce_native::BuildProfile,
        #[arg(long, default_value_t = 30000)]
        timeout_ms: u64,
        #[arg(long)]
        background: bool,
        #[arg(long, default_value = "target/native-cache")]
        cache: PathBuf,
    },
    /// Execute precompiled x64 DLLs without invoking a compiler.
    Dll {
        #[command(subcommand)]
        action: dll::Action,
    },
    Symbol {
        name: String,
        address: String,
    },
    Jobs,
    Stop,
    Wait {
        milliseconds: Option<u64>,
    },
    Quit,
    Benchmark {
        #[arg(long, default_value = "64,256,1024")]
        sizes: String,
        #[arg(long, default_value_t = 3)]
        repeats: usize,
        #[arg(long, default_value = "target/benchmarks/baseline.json")]
        output: PathBuf,
    },
    #[command(hide = true)]
    BenchWorker {
        #[arg(long)]
        size: usize,
        #[arg(long)]
        scenario: String,
        #[arg(long)]
        workers: usize,
    },
}
#[derive(Subcommand)]
enum TableAction {
    Move {
        id: u32,
        #[arg(long)]
        parent: Option<u32>,
        #[arg(long)]
        position: Option<usize>,
    },
    Tree {
        id: Option<u32>,
    },
    Batch {
        #[arg(value_parser = ["read", "write", "activate", "deactivate"])]
        operation: String,
        #[arg(long, value_delimiter = ',')]
        ids: Vec<u32>,
        #[arg(long)]
        recursive: bool,
        #[arg(long)]
        include_scripts: bool,
        #[arg(long)]
        stop_on_error: bool,
        #[arg(long)]
        values: Option<String>,
        #[arg(long)]
        verify: bool,
    },
    Load {
        file: PathBuf,
    },
    Save {
        file: PathBuf,
    },
    List,
    Add {
        description: String,
        ty: ValueType,
        address: String,
        #[arg(long)]
        parent: Option<u32>,
    },
    Set {
        id: u32,
        field: String,
        value: String,
    },
    Remove {
        id: u32,
    },
    Read {
        id: u32,
    },
    Write {
        id: u32,
        value: String,
        #[arg(long)]
        verify: bool,
    },
    Activate {
        id: u32,
    },
    Deactivate {
        id: u32,
    },
    RunLua,
}
struct Job {
    pointer_progress: Option<Arc<PointerProgress>>,
    handle: JoinHandle<Result<Value>>,
    cancel: Cancellation,
    snapshot_progress: Option<Arc<SnapshotProgress>>,
}
struct Session {
    persistent: bool,
    dlls: ce_native::DllRegistry,
    context: Option<ScriptContext>,
    lua: Option<Arc<Mutex<LuaRuntime>>>,
    scan: Option<ScanSession>,
    job: Option<Job>,
    interrupt: Arc<Mutex<Option<Cancellation>>>,
    interactive: bool,
}
impl Session {
    fn context(&self) -> Result<ScriptContext> {
        self.context
            .clone()
            .ok_or_else(|| invalid("attach to a process first"))
    }
    fn stop(&mut self) -> Result<Value> {
        if let Some(job) = self.job.take() {
            job.cancel.cancel();
            *self.interrupt.lock().expect("interrupt lock") =
                self.context.as_ref().map(|c| c.cancel.clone());
            match job.handle.join() {
                Ok(Err(error)) if is_cancelled(&error) => {
                    Ok(json!({"stopped":true,"logs":error_logs(&error)}))
                }
                Ok(result) => result,
                Err(_) => Err(Error::Script("script thread panicked".into())),
            }
        } else {
            Ok(json!({"stopped":false}))
        }
    }
    fn detach(&mut self) -> Result<()> {
        let stopped = self.stop();
        if let Some(lua) = &self.lua {
            lua.lock().map_err(|_| invalid("Lua lock"))?.cleanup()?;
        }
        self.dlls.shutdown()?;
        if let Some(context) = self.context.take() {
            context.freezes.shutdown();
        }
        self.lua = None;
        self.scan = None;
        *self.interrupt.lock().expect("interrupt lock") = None;
        stopped.map(|_| ())
    }
    fn attach(&mut self, pid: u32) -> Result<Value> {
        self.detach()?;
        let context = ScriptContext::new(Arc::new(ProcessSession::open(pid)?));
        let width = context.memory.pointer_width();
        self.lua = Some(Arc::new(Mutex::new(LuaRuntime::new(context.clone())?)));
        *self.interrupt.lock().expect("interrupt lock") = Some(context.cancel.clone());
        self.context = Some(context);
        Ok(json!({"pid":pid,"pointer_width":width}))
    }
    fn finish(&mut self) -> Result<Value> {
        if let Some(job) = self.job.take() {
            let result = job
                .handle
                .join()
                .map_err(|_| Error::Script("script thread panicked".into()))?;
            *self.interrupt.lock().expect("interrupt lock") =
                self.context.as_ref().map(|c| c.cancel.clone());
            result
        } else {
            Ok(json!({"running":false}))
        }
    }
    fn start_job(
        &mut self,
        background: bool,
        task: impl FnOnce(ScriptContext) -> Result<Value> + Send + 'static,
    ) -> Result<Value> {
        let context = ce_native::NativeContext::from_script(self.context()?);
        self.start_native_job(background, context, move |context| {
            task(context.script.unwrap())
        })
    }
    fn start_native_job(
        &mut self,
        background: bool,
        context: ce_native::NativeContext,
        task: impl FnOnce(ce_native::NativeContext) -> Result<Value> + Send + 'static,
    ) -> Result<Value> {
        if self.job.as_ref().is_some_and(|j| !j.handle.is_finished()) {
            return Err(invalid("a script is running; use wait or stop first"));
        }
        if self.job.is_some() {
            self.finish()?;
        }
        context.cancel.reset();
        context
            .logs
            .lock()
            .map_err(|_| invalid("log lock"))?
            .clear();
        let cancel = context.cancel.clone();
        *self.interrupt.lock().expect("interrupt lock") = Some(cancel.clone());
        self.job = Some(Job {
            pointer_progress: None,
            cancel,
            snapshot_progress: None,
            handle: std::thread::spawn(move || {
                let result = task(context.clone());
                let logs = context
                    .logs
                    .lock()
                    .map_err(|_| invalid("log lock"))?
                    .clone();
                match result {
                    Ok(result) => Ok(json!({"result":result,"logs":logs})),
                    Err(error) => Err(Error::ScriptOutput {
                        source: Box::new(error),
                        logs,
                    }),
                }
            }),
        });
        if background || self.interactive {
            Ok(json!({"running":true}))
        } else {
            self.finish()
        }
    }
    fn run_lua(&mut self, source: String, name: String, background: bool) -> Result<Value> {
        let lua = self.lua.clone().ok_or_else(|| invalid("attach first"))?;
        self.start_job(background, move |_| {
            lua.lock()
                .map_err(|_| invalid("Lua lock"))?
                .execute(&source, &name)?;
            Ok(json!({"completed":true}))
        })
    }
    fn execute(&mut self, action: Action) -> Result<Value> {
        if self.job.as_ref().is_none_or(|j| j.handle.is_finished())
            && let Some(context) = &self.context
        {
            context.cancel.reset();
        }
        match action {
            Action::Pointer { action } => pointers::execute(self, action),
            Action::Snapshot { action } => snapshots::execute(self, action),
            Action::Runtime => Ok(ce_lua::runtime_info()),
            Action::Processes => Ok(json!(ProcessSession::list()?)),
            Action::Modules => Ok(json!(self.context()?.memory.modules()?)),
            Action::Regions => Ok(json!(self.context()?.memory.regions()?)),
            Action::Attach { pid } => self.attach(pid),
            Action::Detach => {
                self.detach()?;
                Ok(json!({"detached":true}))
            }
            Action::Read {
                address,
                ty,
                length,
            } => {
                let ctx = self.context()?;
                let address = ctx.resolve(&address)?;
                let length = ty.width().unwrap_or(length);
                if length > 16 * 1024 * 1024 {
                    return Err(invalid("read limit is 16 MiB"));
                }
                let mut bytes = vec![0; length];
                read_exact(&*ctx.memory, address, &mut bytes)?;
                Ok(json!({"address":address,"value":ty.format(&bytes),"bytes":bytes}))
            }
            Action::Write {
                address,
                ty,
                value,
                verify,
            } => {
                let ctx = self.context()?;
                let address = ctx.resolve(&address)?;
                Ok(
                    json!({"address":address,"written":write_exact(&*ctx.memory,address,&ty.encode(&value)?,verify)?}),
                )
            }
            Action::Scan {
                rounding,
                address_suffix,
                copy_on_write,
                ty,
                value,
                mode,
                upper,
                start,
                end,
                module,
                alignment,
                workers,
                memory_mib,
                epsilon,
                writable,
                executable,
                kind,
            } => {
                let ctx = self.context()?;
                let mut options = ScanOptions {
                    address_suffix,
                    copy_on_write,
                    start: ctx.resolve(&start)?,
                    end: end
                        .map(|s| ctx.resolve(&s))
                        .transpose()?
                        .unwrap_or(u64::MAX),
                    module,
                    alignment,
                    memory_budget: memory_mib
                        .checked_mul(1024 * 1024)
                        .ok_or_else(|| invalid("memory budget overflow"))?,
                    writable,
                    executable,
                    ..ScanOptions::default()
                };
                if let Some(workers) = workers {
                    options.workers = workers;
                }
                options.kind = kind
                    .map(|s| match s.as_str() {
                        "private" => Ok(RegionKind::Private),
                        "mapped" => Ok(RegionKind::Mapped),
                        "image" => Ok(RegionKind::Image),
                        _ => Err(invalid("kind must be private, mapped or image")),
                    })
                    .transpose()?;
                let mut scan = ScanSession::new(ctx.memory.clone(), ty, options);
                let stats = scan.first(
                    ScanQuery {
                        rounding,
                        mode,
                        value: value.unwrap_or_default(),
                        upper,
                        epsilon,
                    },
                    &ctx.cancel,
                )?;
                self.scan = Some(scan);
                Ok(json!(stats))
            }
            Action::Next {
                rounding,
                value,
                mode,
                upper,
                epsilon,
            } => {
                let ctx = self.context()?;
                let scan = self
                    .scan
                    .as_mut()
                    .ok_or_else(|| invalid("run scan first"))?;
                Ok(json!(scan.next(
                    ScanQuery {
                        rounding,
                        mode,
                        value: value.unwrap_or_default(),
                        upper,
                        epsilon
                    },
                    &ctx.cancel
                )?))
            }
            Action::Results { offset, limit } => {
                let scan = self
                    .scan
                    .as_ref()
                    .ok_or_else(|| invalid("run scan first"))?;
                Ok(json!({"stats":scan.stats(),"results":scan.page(offset,limit)?}))
            }
            Action::Freeze {
                id,
                address,
                ty,
                value,
                interval_ms,
            } => {
                self.context()?.freezes.set(
                    id,
                    AddressExpr::new(address),
                    ty.encode(&value)?,
                    Duration::from_millis(interval_ms),
                )?;
                Ok(json!({"frozen":id}))
            }
            Action::Unfreeze { id } => {
                self.context()?.freezes.remove(id);
                Ok(json!({"unfrozen":id}))
            }
            Action::Freezes => Ok(json!(self.context()?.freezes.statuses())),
            Action::Symbol { name, address } => {
                let ctx = self.context()?;
                let address = ctx.resolve(&address)?;
                ctx.symbols
                    .write()
                    .map_err(|_| invalid("symbol lock"))?
                    .insert(name.to_ascii_lowercase(), address);
                Ok(json!({"address":address}))
            }
            Action::Table { action } => self.table(action),
            Action::Lua { file, background } => self.run_lua(
                std::fs::read_to_string(&file)?,
                file.to_string_lossy().into(),
                background,
            ),
            Action::Dll { action } => dll::execute(self, action),
            Action::Aa { action } => aa::execute(self, action),
            Action::Cpp {
                file,
                mode,
                profile,
                timeout_ms,
                background,
                cache,
            } => {
                let mode: ce_native::DllMode = mode.parse()?;
                if timeout_ms == 0 {
                    return Err(invalid("timeout must be positive"));
                }
                let registry = self.dlls.clone();
                self.start_job(background,move|context|{
                    let compiled = ce_native::compile(&file, profile, &cache)?;
                    let host = std::env::current_exe()?.with_file_name("cer-script-host.exe");
                    let native=ce_native::NativeContext::from_script(context);
                    let report = registry.execute_once(&host,&compiled.dll,ce_native::DllInvocation::Cer,native,mode,Duration::from_millis(timeout_ms))?;
                    Ok(json!({"compilation":compiled,"mode":mode,"execution_seconds":report.execution_seconds}))
                })
            }
            Action::Jobs => Ok(
                json!({"running":self.job.as_ref().is_some_and(|j|!j.handle.is_finished()),"completed":self.job.as_ref().is_some_and(|j|j.handle.is_finished()),"snapshot":snapshots::progress(self.job.as_ref()),"pointer":pointers::progress(self.job.as_ref())}),
            ),
            Action::Stop => self.stop(),
            Action::Wait {
                milliseconds: Some(millis),
            } => {
                let cancel = self
                    .job
                    .as_ref()
                    .map(|job| job.cancel.clone())
                    .or_else(|| self.context.as_ref().map(|ctx| ctx.cancel.clone()))
                    .unwrap_or_default();
                let start = Instant::now();
                while start.elapsed() < Duration::from_millis(millis) {
                    cancel.check()?;
                    std::thread::sleep(Duration::from_millis(10));
                }
                Ok(json!({"waited_ms":millis}))
            }
            Action::Wait { milliseconds: None } => self.finish(),
            Action::Quit => {
                self.detach()?;
                Ok(json!({"quit":true}))
            }
            Action::Benchmark {
                sizes,
                repeats,
                output,
            } => benchmark::run(&sizes, repeats, &output),
            Action::BenchWorker {
                size,
                scenario,
                workers,
            } => benchmark::worker(size, &scenario, workers),
        }
    }
    fn table(&mut self, action: TableAction) -> Result<Value> {
        let context = self.context()?;
        match action {
            TableAction::Load { file } => {
                self.stop()?;
                let table = CheatTable::load(file)?;
                if let Some(lua) = &self.lua {
                    lua.lock().map_err(|_| invalid("Lua lock"))?.cleanup()?;
                }
                self.dlls.shutdown()?;
                for status in context.freezes.statuses() {
                    context.freezes.remove(status.id);
                }
                let records = table.records()?;
                *context.table.lock().map_err(|_| invalid("table lock"))? = table;
                context
                    .active_scripts
                    .lock()
                    .map_err(|_| invalid("script state lock"))?
                    .clear();
                context.cancel.reset();
                self.lua = Some(Arc::new(Mutex::new(LuaRuntime::new(context.clone())?)));
                Ok(json!({"entries":records,"scripts_executed":false}))
            }
            TableAction::Save { file } => {
                context
                    .table
                    .lock()
                    .map_err(|_| invalid("table lock"))?
                    .save(&file)?;
                Ok(json!({"saved":file}))
            }
            TableAction::List => Ok(json!(
                context
                    .table
                    .lock()
                    .map_err(|_| invalid("table lock"))?
                    .records()?
            )),
            TableAction::Add {
                description,
                ty,
                address,
                parent,
            } => Ok(
                json!({"id":context.table.lock().map_err(|_|invalid("table lock"))?.add(&description,ty,&address,parent)?}),
            ),
            TableAction::Set { id, field, value } => {
                self.lua
                    .as_ref()
                    .ok_or_else(|| invalid("attach first"))?
                    .lock()
                    .map_err(|_| invalid("Lua lock"))?
                    .set_record_field(id, &field, &value)?;
                Ok(json!({"updated":id}))
            }
            TableAction::Move {
                id,
                parent,
                position,
            } => {
                context
                    .table
                    .lock()
                    .map_err(|_| invalid("table lock"))?
                    .move_record(id, parent, position)?;
                Ok(json!({"moved":id,"parent":parent}))
            }
            TableAction::Tree { id } => {
                let table = context.table.lock().map_err(|_| invalid("table lock"))?;
                let ids: Vec<_> = id.into_iter().collect();
                Ok(json!(
                    table
                        .selected_ids(&ids, true)?
                        .into_iter()
                        .map(|id| table.record(id))
                        .collect::<Result<Vec<_>>>()?
                ))
            }
            TableAction::Batch {
                operation,
                ids,
                recursive,
                include_scripts,
                stop_on_error,
                values,
                verify,
            } => {
                let operation =
                    serde_json::from_value(json!(operation)).map_err(|e| invalid(e.to_string()))?;
                let values = values
                    .map(|s| serde_json::from_str(&s))
                    .transpose()
                    .map_err(|e| invalid(e.to_string()))?
                    .unwrap_or_default();
                let request = TableBatchRequest {
                    operation,
                    ids,
                    recursive,
                    include_scripts,
                    stop_on_error,
                    values,
                    verify,
                };
                let lua = self.lua.clone().ok_or_else(|| invalid("attach first"))?;
                self.start_job(false, move |_| {
                    serde_json::to_value(
                        lua.lock()
                            .map_err(|_| invalid("Lua lock"))?
                            .table_batch(&request)?,
                    )
                    .map_err(|e| invalid(e.to_string()))
                })
            }
            TableAction::Remove { id } => {
                self.lua
                    .as_ref()
                    .ok_or_else(|| invalid("attach first"))?
                    .lock()
                    .map_err(|_| invalid("Lua lock"))?
                    .remove_record(id)?;
                Ok(json!({"removed":id}))
            }
            TableAction::Read { id } => {
                let r = context
                    .table
                    .lock()
                    .map_err(|_| invalid("table lock"))?
                    .record(id)?;
                r.ensure_supported()?;
                let ty = r.value_type.ok_or_else(|| invalid("unsupported entry"))?;
                let address = r.address.resolve(&*context.memory, &context.symbols)?;
                self.execute(Action::Read {
                    address: format!("{address:X}"),
                    ty,
                    length: r.length,
                })
            }
            TableAction::Write { id, value, verify } => {
                Ok(json!({"written":context.write_record(id,&value,verify)?}))
            }
            TableAction::Activate { id } => self.run_lua(
                format!("getAddressList().getMemoryRecordByID({id}).Active = true"),
                format!("enable entry {id}"),
                false,
            ),
            TableAction::Deactivate { id } => {
                self.stop()?;
                context.cancel.reset();
                self.run_lua(
                    format!("getAddressList().getMemoryRecordByID({id}).Active = false"),
                    format!("disable entry {id}"),
                    false,
                )
            }
            TableAction::RunLua => {
                let source = context
                    .table
                    .lock()
                    .map_err(|_| invalid("table lock"))?
                    .lua_script();
                self.run_lua(source, "table Lua".into(), false)
            }
        }
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.detach();
    }
}
fn emit(value: &Value, json_output: bool) {
    if json_output {
        println!("{value}");
    } else {
        println!(
            "{}",
            serde_json::to_string_pretty(value).expect("JSON value")
        );
    }
}
fn is_cancelled(error: &Error) -> bool {
    match error {
        Error::Cancelled => true,
        Error::ScriptOutput { source, .. } => is_cancelled(source),
        _ => false,
    }
}
fn error_logs(error: &Error) -> &[String] {
    match error {
        Error::ScriptOutput { logs, .. } => logs,
        _ => &[],
    }
}
fn error_value(error: &Error) -> Value {
    if matches!(error, Error::ScriptOutput { .. }) {
        json!({"error":error.to_string(),"logs":error_logs(error)})
    } else {
        json!({"error":error.to_string()})
    }
}
fn run() -> Result<()> {
    let args = Args::parse();
    if let Some(code) =
        lua_backend::dispatch(args.lua_version.as_deref(), args.lua_dispatched.as_deref())?
    {
        std::process::exit(code);
    }
    let interrupt = Arc::new(Mutex::new(None::<Cancellation>));
    let signal = interrupt.clone();
    ctrlc::set_handler(move || {
        if let Some(cancel) = signal.lock().expect("interrupt lock").as_ref() {
            cancel.cancel();
        }
    })
    .map_err(|e| invalid(e.to_string()))?;
    let mut session = Session {
        persistent: args.command.is_none(),
        dlls: ce_native::DllRegistry::default(),
        context: None,
        lua: None,
        scan: None,
        job: None,
        interrupt,
        interactive: false,
    };
    let json_output = args.json;
    let result = drive(&mut session, args);
    if let Err(error) = session.detach() {
        emit(
            &json!({"cleanup_failed":error.to_string(),"session_retained":true,"dlls":session.dlls.list()?,
            "aa":session.lua.as_ref().map(|lua|lua.lock().map_err(|_|invalid("Lua lock"))?.aa_list()).transpose()?}),
            json_output,
        );
        // Keep ownership and a usable command session after cleanup failure, including
        // EOF in a command file. A live injected call is never freed by process exit.
        session.interactive = true;
        session.persistent = true;
        let stdin = std::io::stdin();
        let mut input = stdin.lock();
        loop {
            let mut line = String::new();
            if input.read_line(&mut line)? == 0 {
                std::thread::sleep(Duration::from_millis(500));
                if session.detach().is_ok() {
                    break;
                }
                continue;
            }
            match execute_line(&mut session, &line, json_output) {
                Ok(true) => break,
                Ok(false) => (),
                Err(error) => emit(&error_value(&error), json_output),
            }
        }
    }
    result
}
fn drive(session: &mut Session, args: Args) -> Result<()> {
    if let Some(pid) = args.pid {
        session.attach(pid)?;
    }
    if let Some(command) = args.command {
        emit(&session.execute(command)?, args.json);
        // A one-shot CLI invocation cannot leave a managed job behind. Drain a
        // background job before exit; REPL/batch sessions retain jobs/wait/stop.
        if session.job.is_some() {
            emit(&session.finish()?, args.json);
        }
        return Ok(());
    }
    if let Some(path) = args.commands {
        for (index, line) in std::fs::read_to_string(path)?.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let quit = execute_line(session, line, args.json).map_err(|e| {
                let message = invalid(format!("batch line {}: {e}", index + 1));
                if let Error::ScriptOutput { logs, .. } = e {
                    Error::ScriptOutput {
                        source: Box::new(message),
                        logs,
                    }
                } else {
                    message
                }
            })?;
            if quit {
                break;
            }
        }
        return Ok(());
    }
    session.interactive = true;
    let stdin = std::io::stdin();
    let mut input = stdin.lock();
    loop {
        if !args.json {
            print!("cer> ");
            std::io::stdout().flush()?;
        }
        let mut line = String::new();
        if input.read_line(&mut line)? == 0 {
            break;
        }
        if line.trim().is_empty() {
            continue;
        }
        let result = execute_line(session, &line, args.json);
        match result {
            Ok(quit) => {
                if quit {
                    break;
                }
            }
            Err(error) => emit(&error_value(&error), args.json),
        }
    }
    Ok(())
}
enum SessionCommand {
    Execute { pid: Option<u32>, action: Action },
    Display { field: &'static str, text: String },
}
fn parse_command(line: &str) -> Result<SessionCommand> {
    let line = line.trim_end_matches(['\r', '\n']);
    let mut words = shlex::split(line).ok_or_else(|| invalid("unclosed command quote"))?;
    if words.first().is_some_and(|word| {
        word.eq_ignore_ascii_case("cer") || word.eq_ignore_ascii_case("cer.exe")
    }) {
        words.remove(0);
    }
    let args = match Args::try_parse_from(std::iter::once("cer".to_owned()).chain(words)) {
        Ok(args) => args,
        Err(error) => {
            let field = match error.kind() {
                ErrorKind::DisplayHelp => "help",
                ErrorKind::DisplayVersion => "version",
                _ => return Err(invalid(error.to_string())),
            };
            return Ok(SessionCommand::Display {
                field,
                text: error.to_string(),
            });
        }
    };
    if args.json
        || args.commands.is_some()
        || args.lua_version.is_some()
        || args.lua_dispatched.is_some()
    {
        return Err(invalid(
            "--json, --commands and --lua-version are startup options; pass them when starting cer",
        ));
    }
    match (args.pid, args.command) {
        (pid, Some(action)) => Ok(SessionCommand::Execute { pid, action }),
        (Some(pid), None) => Ok(SessionCommand::Execute {
            pid: None,
            action: Action::Attach { pid },
        }),
        (None, None) => Err(invalid("missing command; use --help to list commands")),
    }
}
fn execute_line(session: &mut Session, line: &str, json_output: bool) -> Result<bool> {
    match parse_command(line)? {
        SessionCommand::Execute { pid, action } => {
            if let Some(pid) = pid {
                session.attach(pid)?;
            }
            let value = session.execute(action)?;
            let quit = value.get("quit") == Some(&Value::Bool(true));
            emit(&value, json_output);
            Ok(quit)
        }
        SessionCommand::Display { field, text } => {
            if json_output {
                emit(&json!({(field):text}), true);
            } else {
                print!("{text}");
            }
            Ok(false)
        }
    }
}
fn main() {
    if let Err(error) = run() {
        eprintln!("{}", error_value(&error));
        std::process::exit(1);
    }
}

#[cfg(test)]
mod dll_tests {
    use super::*;
    #[test]
    fn dll_commands_parse_in_startup_and_session_forms() {
        let args = Args::try_parse_from([
            "cer",
            "dll",
            "call",
            "sample.dll",
            "--entry",
            "add",
            "--spec",
            "spec.json",
        ])
        .unwrap();
        assert!(args.pid.is_none());
        assert!(matches!(
            args.command,
            Some(Action::Dll {
                action: dll::Action::Call { .. }
            })
        ));
        assert!(matches!(
            parse_command("--pid 123 dll run '中文 sample.dll' --mode inproc --background")
                .unwrap(),
            SessionCommand::Execute {
                pid: Some(123),
                action: Action::Dll {
                    action: dll::Action::Run { .. }
                }
            }
        ));
        assert!(Args::try_parse_from(["cer", "dll", "run", "x.dll", "--mode", "injected"]).is_ok());
        assert!(Args::try_parse_from(["cer", "dll", "call", "x.dll", "--entry", "f"]).is_err());
    }
    #[test]
    fn targetless_job_uses_its_own_cancel_logs_and_wait() {
        let mut session = Session {
            persistent: true,
            dlls: ce_native::DllRegistry::default(),
            context: None,
            lua: None,
            scan: None,
            job: None,
            interrupt: Arc::default(),
            interactive: false,
        };
        let context = ce_native::NativeContext::default();
        let logs = context.logs.clone();
        session
            .start_native_job(true, context, move |context| {
                assert!(context.script.is_none());
                logs.lock().unwrap().push("ordinary job".into());
                while !context.cancel.is_cancelled() {
                    std::thread::sleep(Duration::from_millis(1));
                }
                context.cancel.check()?;
                Ok(json!({}))
            })
            .unwrap();
        assert_eq!(session.execute(Action::Jobs).unwrap()["running"], true);
        assert_eq!(session.stop().unwrap()["stopped"], true);
        assert!(session.interrupt.lock().unwrap().is_none());
        let result = session
            .start_native_job(false, ce_native::NativeContext::default(), |context| {
                context.logs.lock().unwrap().push("returned".into());
                Ok(json!({"value":7}))
            })
            .unwrap();
        assert_eq!(result["result"]["value"], 7);
        assert_eq!(result["logs"], json!(["returned"]));
        let error = session
            .start_native_job(false, ce_native::NativeContext::default(), |context| {
                context
                    .logs
                    .lock()
                    .unwrap()
                    .push("captured before failure".into());
                Err(Error::Script("expected".into()))
            })
            .unwrap_err();
        assert_eq!(
            error_value(&error)["logs"],
            json!(["captured before failure"])
        );
    }
}
