use super::*;
use ce_aa::ActivationState;
pub use ce_aa::SourceOrigin;
use ce_aa::{ActivationHandle, ActivationInfo, Diagnostic, Engine, SourceDocument};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

#[derive(Clone)]
pub(crate) struct Coordinator {
    engine: Arc<Mutex<Engine>>,
    records: Arc<Mutex<BTreeMap<u32, ActivationHandle>>>,
    busy: Arc<Mutex<BTreeSet<u32>>>,
    cleaning: Arc<std::sync::atomic::AtomicBool>,
    documents: Arc<Mutex<BTreeMap<u64, Arc<SourceDocument>>>>,
    working_directory: PathBuf,
}
impl Coordinator {
    fn new(context: &ScriptContext, executor: Arc<dyn ce_aa::AaExecutor>) -> Result<Self> {
        Ok(Self {
            engine: Arc::new(Mutex::new(Engine::with_executor(
                context.memory.clone(),
                context.symbols.clone(),
                executor,
            ))),
            records: Arc::default(),
            busy: Arc::default(),
            cleaning: Arc::default(),
            documents: Arc::default(),
            working_directory: std::env::current_dir()?,
        })
    }
}
#[derive(Clone)]
struct DisableInfo(ActivationHandle);
impl mlua::UserData for DisableInfo {}
struct Expansion {
    text: String,
    binaries: ce_aa::BinaryAssets,
    origins: Vec<usize>,
    document: Arc<SourceDocument>,
}
impl Expansion {
    fn prepared(&self) -> ce_aa::PreparedScript {
        ce_aa::PreparedScript {
            text: self.text.clone(),
            binaries: self.binaries.clone(),
            locations: self
                .origins
                .iter()
                .map(|&line| self.document.location(line))
                .collect(),
        }
    }
    fn diagnostic(&self, mut error: Diagnostic) -> Error {
        error.line = self
            .origins
            .get(error.line.saturating_sub(1))
            .copied()
            .unwrap_or(error.line);
        Error::Script(self.document.diagnostic(error).to_string())
    }
}
fn coordinator(lua: &Lua) -> mlua::Result<Coordinator> {
    lua.app_data_ref::<Coordinator>()
        .map(|v| v.clone())
        .ok_or_else(|| lua_error("AA coordinator unavailable"))
}
fn expand(
    lua: &Lua,
    context: &ScriptContext,
    document: Arc<SourceDocument>,
    enable: bool,
    syntaxcheck: bool,
    activation: Option<ActivationHandle>,
) -> Result<Expansion> {
    let selected = ce_aa::section(&document.text, enable)
        .map_err(|e| Error::Script(document.diagnostic(e).to_string()))?;
    let markers = ce_aa::language_markers(&selected);
    let previous: Value = lua
        .globals()
        .get("syntaxcheck")
        .map_err(|e| Error::Script(e.to_string()))?;
    lua.globals()
        .set("syntaxcheck", syntaxcheck)
        .map_err(|e| Error::Script(e.to_string()))?;
    let result = (|| -> mlua::Result<Expansion> {
        let mut expansion = Expansion {
            text: String::new(),
            binaries: ce_aa::BinaryAssets::new(),
            origins: Vec::new(),
            document: document.clone(),
        };
        let mut lua_mode = false;
        let mut block = String::new();
        let mut first = 1;
        let flush = |block: &mut String, first: usize, out: &mut Expansion| -> mlua::Result<()> {
            if block.trim().is_empty() {
                block.clear();
                return Ok(());
            }
            let code = format!("{}{}", "\n".repeat(first - 1), block);
            let location = document.location(first);
            let result = lua
                .load(&code)
                .set_name(format!(
                    "AA Lua block at {}:{}",
                    location.origin, location.line
                ))
                .eval::<Value>()?;
            match result {
                Value::Nil => (),
                Value::String(text) => {
                    let text = text.to_str()?;
                    if out.text.len().saturating_add(text.len()).saturating_add(1) > 1024 * 1024 {
                        return Err(lua_error("expanded script exceeds 1 MiB"));
                    }
                    for line in text.lines() {
                        out.text.push_str(line);
                        out.text.push('\n');
                        out.origins.push(first);
                    }
                }
                _ => return Err(lua_error("AA Lua blocks must return nil or assembly text")),
            }
            block.clear();
            Ok(())
        };
        for (index, line) in selected.lines().enumerate() {
            if let Some(mode) = markers[index] {
                if lua_mode {
                    flush(&mut block, first, &mut expansion)?;
                }
                lua_mode = mode;
                first = index + 2;
                expansion.text.push('\n');
                expansion.origins.push(index + 1);
            } else if lua_mode {
                block.push_str(line);
                block.push('\n');
                expansion.text.push('\n');
                expansion.origins.push(index + 1);
            } else {
                if let Some(bytes) = document.binary(index + 1) {
                    expansion
                        .binaries
                        .insert(expansion.origins.len() + 1, bytes);
                }
                expansion.text.push_str(line);
                expansion.text.push('\n');
                expansion.origins.push(index + 1);
            }
        }
        if lua_mode {
            flush(&mut block, first, &mut expansion)?;
        }
        // CE expands every Lua block first, then processes inline calls in source order.
        let filtered = ce_aa::filter_architecture(&expansion.text, context.memory.pointer_width())
            .map_err(|e| lua_error(expansion.diagnostic(e)))?;
        let visible = ce_aa::assembly_lines(&filtered);
        let mut output = String::new();
        for (index, raw) in filtered.lines().enumerate() {
            let Some(line) = visible[index].as_deref() else {
                output.push_str(raw);
                output.push('\n');
                continue;
            };
            match ce_aa::inline_lua(line, index + 1)
                .map_err(|e| lua_error(expansion.diagnostic(e)))?
            {
                Some(code) => {
                    let location = document.location(expansion.origins[index]);
                    lua.load(code)
                        .set_name(format!(
                            "AA luacall at {}:{}",
                            location.origin, location.line
                        ))
                        .exec()
                        .map_err(|e| {
                            lua_error(
                                expansion.diagnostic(Diagnostic::new(index + 1, e.to_string())),
                            )
                        })?;
                }
                None => {
                    if let Some(path) = ce_aa::library_argument(line, index + 1)
                        .map_err(|e| lua_error(expansion.diagnostic(e)))?
                    {
                        let origin_line = expansion.origins[index];
                        let path = document
                            .resolve_path(origin_line, &path, Some("dll"))
                            .map_err(lua_error)?;
                        let state = coordinator(lua)?;
                        state
                            .engine
                            .lock()
                            .map_err(|_| lua_error("AA lock"))?
                            .load_library(
                                path,
                                ce_aa::ExecutionSource {
                                    source: document.original.clone(),
                                    location: document.location(origin_line),
                                },
                                activation,
                                &context.cancel,
                            )
                            .map_err(|e| {
                                lua_error(expansion.diagnostic(Diagnostic {
                                    line: index + 1,
                                    ..e
                                }))
                            })?;
                    } else {
                        output.push_str(line);
                    }
                }
            }
            output.push('\n');
        }
        expansion.text = output;
        Ok(expansion)
    })();
    // Restore even after a Lua error. Checks intentionally execute Lua and are not side-effect-free.
    let restored = lua.globals().set("syntaxcheck", previous);
    let output = result.map_err(|e| Error::Script(e.to_string()))?;
    restored.map_err(|e| Error::Script(e.to_string()))?;
    Ok(output)
}
fn enable(lua: &Lua, context: &ScriptContext, source: &str) -> Result<ActivationHandle> {
    enable_with_origin(lua, context, source, SourceOrigin::default())
}
fn enable_with_origin(
    lua: &Lua,
    context: &ScriptContext,
    source: &str,
    origin: SourceOrigin,
) -> Result<ActivationHandle> {
    let state = coordinator(lua).map_err(|e| Error::Script(e.to_string()))?;
    if state.cleaning.load(std::sync::atomic::Ordering::Acquire) {
        return Err(invalid("cannot enable scripts during session cleanup"));
    }
    let document = Arc::new(
        SourceDocument::load_for_target(
            source,
            origin,
            &state.working_directory,
            context.memory.pointer_width(),
        )
        .map_err(|e| Error::Script(e.to_string()))?,
    );
    let handle = state
        .engine
        .lock()
        .map_err(|_| invalid("AA lock"))?
        .reserve(source)
        .map_err(|e| Error::Script(e.to_string()))?;
    state
        .documents
        .lock()
        .map_err(|_| invalid("AA documents lock"))?
        .insert(handle.id, document.clone());
    let expanded = match expand(lua, context, document, true, false, Some(handle)) {
        Ok(expanded) => expanded,
        Err(error) => {
            state
                .engine
                .lock()
                .map_err(|_| invalid("AA lock"))?
                .abort_preparation(handle)
                .map_err(|cleanup| Error::Script(format!("{error}; cleanup: {cleanup}")))?;
            state
                .documents
                .lock()
                .map_err(|_| invalid("AA documents lock"))?
                .remove(&handle.id);
            return Err(error);
        }
    };
    let result = state
        .engine
        .lock()
        .map_err(|_| invalid("AA lock"))?
        .enable_reserved(handle, &expanded.prepared(), &context.cancel)
        .map_err(|e| expanded.diagnostic(e));
    if let Err(error) = result {
        if state
            .engine
            .lock()
            .map_err(|_| invalid("AA lock"))?
            .source(handle)
            .ok()
            .flatten()
            .is_none()
        {
            state
                .documents
                .lock()
                .map_err(|_| invalid("AA documents lock"))?
                .remove(&handle.id);
        }
        return Err(error);
    }
    Ok(handle)
}
fn stop(lua: &Lua, context: &ScriptContext, handle: ActivationHandle) -> Result<()> {
    let state = coordinator(lua).map_err(|e| Error::Script(e.to_string()))?;
    let needs_stop = state
        .engine
        .lock()
        .map_err(|_| invalid("AA lock"))?
        .begin_disable(handle)
        .map_err(|e| Error::Script(e.to_string()))?;
    let expanded = (|| {
        if !needs_stop || !context.memory.is_alive() {
            return Ok(None);
        }
        let document = state
            .documents
            .lock()
            .map_err(|_| invalid("AA documents lock"))?
            .get(&handle.id)
            .cloned()
            .ok_or_else(|| invalid("AA source snapshot unavailable"))?;
        if document.has_disable_section() {
            expand(lua, context, document, false, false, Some(handle)).map(Some)
        } else {
            Ok(None)
        }
    })();
    let expanded = match expanded {
        Ok(expanded) => expanded,
        Err(error) => {
            state
                .engine
                .lock()
                .map_err(|_| invalid("AA lock"))?
                .stop_failed(handle, &error.to_string())
                .map_err(|e| Error::Script(e.to_string()))?;
            return Err(error);
        }
    };
    state
        .engine
        .lock()
        .map_err(|_| invalid("AA lock"))?
        .stop_prepared(
            handle,
            expanded.as_ref().map(Expansion::prepared).as_ref(),
            &context.cancel,
        )
        .map_err(|e| {
            expanded
                .as_ref()
                .map_or_else(|| Error::Script(e.to_string()), |s| s.diagnostic(e.clone()))
        })
}
fn finish_disable(
    lua: &Lua,
    context: &ScriptContext,
    handle: ActivationHandle,
    timeout: Duration,
) -> Result<()> {
    let state = coordinator(lua).map_err(|e| Error::Script(e.to_string()))?;
    state
        .engine
        .lock()
        .map_err(|_| invalid("AA lock"))?
        .finish_disable(handle, &context.cancel, timeout)
        .map_err(|e| Error::Script(e.to_string()))?;
    state
        .documents
        .lock()
        .map_err(|_| invalid("AA documents lock"))?
        .remove(&handle.id);
    let mut records = state
        .records
        .lock()
        .map_err(|_| invalid("AA records lock"))?;
    let removed: Vec<_> = records
        .iter()
        .filter(|(_, h)| **h == handle)
        .map(|(&id, _)| id)
        .collect();
    for id in removed {
        records.remove(&id);
        context
            .active_scripts
            .lock()
            .map_err(|_| invalid("script state lock"))?
            .remove(&id);
    }
    Ok(())
}
fn disable(lua: &Lua, context: &ScriptContext, handle: ActivationHandle) -> Result<()> {
    let cleanup = Cancellation::default();
    context.cancel.with_override(&cleanup, || {
        stop(lua, context, handle)?;
        finish_disable(lua, context, handle, Duration::from_secs(5))
    })
}
pub(crate) fn activate(lua: &Lua, context: &ScriptContext, id: u32, value: bool) -> Result<()> {
    let record = context
        .table
        .lock()
        .map_err(|_| invalid("table lock"))?
        .record(id)?;
    record.ensure_supported()?;
    let Some(source) = record.script else {
        return context.set_active(id, value);
    };
    let state = coordinator(lua).map_err(|e| Error::Script(e.to_string()))?;
    let current = state
        .records
        .lock()
        .map_err(|_| invalid("AA records lock"))?
        .get(&id)
        .copied();
    if value == current.is_some() {
        return Ok(());
    }
    if !state
        .busy
        .lock()
        .map_err(|_| invalid("AA busy lock"))?
        .insert(id)
    {
        return Err(invalid("recursive activation of the same CT record"));
    }
    let result = (|| {
        if value {
            let before: BTreeSet<_> = state
                .engine
                .lock()
                .map_err(|_| invalid("AA lock"))?
                .list()
                .into_iter()
                .map(|r| r.handle.id)
                .collect();
            let origin = context
                .table
                .lock()
                .map_err(|_| invalid("table lock"))?
                .source_path()
                .map(|path| SourceOrigin::table(path, id))
                .unwrap_or_default();
            let result = enable_with_origin(lua, context, &source, origin);
            let handle = match &result {
                Ok(handle) => Some(*handle),
                Err(_) => state
                    .engine
                    .lock()
                    .map_err(|_| invalid("AA lock"))?
                    .list()
                    .into_iter()
                    .find(|r| {
                        !before.contains(&r.handle.id)
                            && r.state == ActivationState::RecoveryRequired
                    })
                    .map(|r| r.handle),
            };
            if let Some(handle) = handle {
                state
                    .records
                    .lock()
                    .map_err(|_| invalid("AA records lock"))?
                    .insert(id, handle);
                context
                    .active_scripts
                    .lock()
                    .map_err(|_| invalid("script state lock"))?
                    .insert(id);
            }
            result.map(|_| ())
        } else {
            disable(lua, context, current.unwrap())?;
            state
                .records
                .lock()
                .map_err(|_| invalid("AA records lock"))?
                .remove(&id);
            context
                .active_scripts
                .lock()
                .map_err(|_| invalid("script state lock"))?
                .remove(&id);
            Ok(())
        }
    })();
    state
        .busy
        .lock()
        .map_err(|_| invalid("AA busy lock"))?
        .remove(&id);
    result
}
pub(crate) fn before_edit(
    lua: &Lua,
    context: &ScriptContext,
    id: u32,
    descendants: bool,
) -> Result<()> {
    let ids = context
        .table
        .lock()
        .map_err(|_| invalid("table lock"))?
        .selected_ids(&[id], descendants)?;
    let state = coordinator(lua).map_err(|e| Error::Script(e.to_string()))?;
    let mut active: Vec<_> = state
        .records
        .lock()
        .map_err(|_| invalid("AA records lock"))?
        .iter()
        .filter(|(id, _)| ids.contains(id))
        .map(|(&id, &handle)| (handle.id, id))
        .collect();
    active.sort_unstable();
    for (_, id) in active.into_iter().rev() {
        activate(lua, context, id, false)?;
    }
    Ok(())
}
pub(crate) fn register(
    lua: &Lua,
    context: ScriptContext,
    executor: Arc<dyn ce_aa::AaExecutor>,
) -> mlua::Result<()> {
    lua.set_app_data(Coordinator::new(&context, executor).map_err(lua_error)?);
    let cer: mlua::Table = lua.globals().get("cer")?;
    cer.set(
        "aaExecutions",
        lua.create_function(|lua, ()| {
            let state = coordinator(lua)?;
            let records = state
                .engine
                .lock()
                .map_err(|_| lua_error("AA lock"))?
                .aa_executions()
                .map_err(lua_error)?;
            snapshots::to_lua(lua, serde_json::json!(records))
        })?,
    )?;
    cer.set(
        "aaLibraries",
        lua.create_function(|lua, ()| {
            let state = coordinator(lua)?;
            let records = state
                .engine
                .lock()
                .map_err(|_| lua_error("AA lock"))?
                .aa_libraries()
                .map_err(lua_error)?;
            snapshots::to_lua(lua, serde_json::json!(records))
        })?,
    )?;
    let waiting = context.clone();
    cer.set(
        "aaWait",
        lua.create_function(move |lua, (id, timeout): (u64, Option<u64>)| {
            let state = coordinator(lua)?;
            let record = state
                .engine
                .lock()
                .map_err(|_| lua_error("AA lock"))?
                .aa_wait(id, timeout, &waiting.cancel)
                .map_err(lua_error)?;
            snapshots::to_lua(lua, serde_json::json!(record))
        })?,
    )?;
    let ctx = context.clone();
    lua.globals().set("autoAssemble", lua.create_function(move |lua, (text, targetself, info): (String, Option<bool>, Option<mlua::AnyUserData>)| {
        if targetself.unwrap_or(false) { return Ok((false, Value::String(lua.create_string("targetself=true is unsupported")?))); }
        let result = if let Some(info) = info {
            let handle = info.borrow::<DisableInfo>()?.0;
            disable(lua, &ctx, handle).map(|_| Some(handle))
        } else { enable(lua, &ctx, &text).map(Some) };
        match result {
            Ok(Some(handle)) => Ok((true, Value::UserData(lua.create_userdata(DisableInfo(handle))?))),
            Ok(None) => Ok((true, Value::Nil)),
            Err(e) => Ok((false, Value::String(lua.create_string(e.to_string())?))),
        }
    })?)?;
    lua.globals().set(
        "autoAssembleCheck",
        lua.create_function(
            move |lua, (text, enabling, targetself): (String, Option<bool>, Option<bool>)| {
                let result = if targetself.unwrap_or(false) {
                    Err(invalid("targetself=true is unsupported"))
                } else {
                    check(lua, &context, &text, enabling.unwrap_or(true))
                };
                match result {
                    Ok(()) => Ok((true, Value::Nil)),
                    Err(e) => Ok((false, Value::String(lua.create_string(e.to_string())?))),
                }
            },
        )?,
    )
}
fn check(lua: &Lua, context: &ScriptContext, text: &str, enabling: bool) -> Result<()> {
    check_with_origin(lua, context, text, enabling, SourceOrigin::default())
}
fn check_with_origin(
    lua: &Lua,
    context: &ScriptContext,
    text: &str,
    enabling: bool,
    origin: SourceOrigin,
) -> Result<()> {
    let state = coordinator(lua).map_err(|e| Error::Script(e.to_string()))?;
    let active = if enabling {
        None
    } else {
        state
            .engine
            .lock()
            .map_err(|_| invalid("AA lock"))?
            .list()
            .into_iter()
            .find(|a| a.source == text)
    };
    let saved = active
        .as_ref()
        .and_then(|a| state.documents.lock().ok()?.get(&a.handle.id).cloned());
    let document = match saved {
        Some(doc) => doc,
        None => Arc::new(
            SourceDocument::load_for_target(
                text,
                origin,
                &state.working_directory,
                context.memory.pointer_width(),
            )
            .map_err(|e| Error::Script(e.to_string()))?,
        ),
    };
    let expanded = expand(
        lua,
        context,
        document,
        enabling,
        true,
        active.as_ref().map(|a| a.handle),
    )?;
    let mut engine = state.engine.lock().map_err(|_| invalid("AA lock"))?;
    if let Some(active) = active {
        return engine
            .check_disable_prepared(active.handle, &expanded.prepared(), &context.cancel)
            .map_err(|e| expanded.diagnostic(e));
    }
    if !enabling {
        return engine
            .check_inactive_disable_prepared(&expanded.prepared(), &context.cancel)
            .map_err(|e| expanded.diagnostic(e));
    }
    engine
        .check_prepared(&expanded.prepared(), &context.cancel)
        .map_err(|e| expanded.diagnostic(e))
}
impl LuaRuntime {
    pub fn aa_executions(&self) -> Result<Vec<ce_aa::ExecutionInfo>> {
        coordinator(&self.lua)
            .map_err(|e| Error::Script(e.to_string()))?
            .engine
            .lock()
            .map_err(|_| invalid("AA lock"))?
            .aa_executions()
            .map_err(|e| Error::Script(e.to_string()))
    }
    pub fn aa_libraries(&self) -> Result<Vec<ce_aa::LibraryInfo>> {
        coordinator(&self.lua)
            .map_err(|e| Error::Script(e.to_string()))?
            .engine
            .lock()
            .map_err(|_| invalid("AA lock"))?
            .aa_libraries()
            .map_err(|e| Error::Script(e.to_string()))
    }
    pub fn aa_wait(&mut self, id: u64, timeout_ms: Option<u64>) -> Result<ce_aa::ExecutionInfo> {
        coordinator(&self.lua)
            .map_err(|e| Error::Script(e.to_string()))?
            .engine
            .lock()
            .map_err(|_| invalid("AA lock"))?
            .aa_wait(id, timeout_ms, &self.context.cancel)
            .map_err(|e| Error::Script(e.to_string()))
    }
    pub fn aa_enable_with_origin(
        &mut self,
        source: &str,
        origin: SourceOrigin,
    ) -> Result<ActivationHandle> {
        enable_with_origin(&self.lua, &self.context, source, origin)
    }
    pub fn aa_check_with_origin(&mut self, source: &str, origin: SourceOrigin) -> Result<()> {
        check_with_origin(&self.lua, &self.context, source, true, origin)
    }
    pub fn aa_enable(&mut self, source: &str) -> Result<ActivationHandle> {
        enable(&self.lua, &self.context, source)
    }
    pub fn aa_check(&mut self, source: &str) -> Result<()> {
        check(&self.lua, &self.context, source, true)
    }
    pub fn aa_disable(&mut self, id: u64) -> Result<()> {
        let state = coordinator(&self.lua).map_err(|e| Error::Script(e.to_string()))?;
        let handle = state
            .engine
            .lock()
            .map_err(|_| invalid("AA lock"))?
            .handle(id);
        disable(&self.lua, &self.context, handle)
    }
    pub fn aa_list(&self) -> Result<Vec<ActivationInfo>> {
        Ok(coordinator(&self.lua)
            .map_err(|e| Error::Script(e.to_string()))?
            .engine
            .lock()
            .map_err(|_| invalid("AA lock"))?
            .list())
    }
    pub fn aa_globals(&self) -> Result<Vec<ce_aa::GlobalAllocationInfo>> {
        coordinator(&self.lua)
            .map_err(|e| Error::Script(e.to_string()))?
            .engine
            .lock()
            .map_err(|_| invalid("AA lock"))?
            .globals()
            .map_err(|e| Error::Script(e.to_string()))
    }
    pub fn aa_clear_globals(&mut self) -> Result<()> {
        coordinator(&self.lua)
            .map_err(|e| Error::Script(e.to_string()))?
            .engine
            .lock()
            .map_err(|_| invalid("AA lock"))?
            .clear_globals()
            .map_err(|e| Error::Script(e.to_string()))
    }
    pub fn cleanup(&mut self) -> Result<()> {
        let state = coordinator(&self.lua).map_err(|e| Error::Script(e.to_string()))?;
        state
            .cleaning
            .store(true, std::sync::atomic::Ordering::Release);
        let result = (|| {
            let mut records = self.aa_list()?;
            records.reverse();
            let cleanup = Cancellation::default();
            self.context.cancel.with_override(&cleanup, || {
                let mut errors = Vec::new();
                for record in &records {
                    if let Err(error) = stop(&self.lua, &self.context, record.handle) {
                        errors.push(error.to_string());
                    }
                }
                let started = Instant::now();
                for record in records {
                    let remaining = Duration::from_secs(5).saturating_sub(started.elapsed());
                    if let Err(error) =
                        finish_disable(&self.lua, &self.context, record.handle, remaining)
                    {
                        errors.push(error.to_string());
                    }
                }
                if errors.is_empty() {
                    Ok(())
                } else {
                    Err(Error::Script(errors.join("; ")))
                }
            })?;
            self.clear_timers();
            scans::cleanup(&self.scans, true);
            self.aa_clear_globals()?;
            Ok(())
        })();
        state
            .cleaning
            .store(false, std::sync::atomic::Ordering::Release);
        result
    }
    pub fn set_record_field(&mut self, id: u32, field: &str, value: &str) -> Result<()> {
        // Validate before running disable, so an invalid edit does not change activation state.
        self.context
            .table
            .lock()
            .map_err(|_| invalid("table lock"))?
            .clone()
            .set(id, field, value)?;
        before_edit(&self.lua, &self.context, id, false)?;
        self.context.set_record_field(id, field, value)
    }
    pub fn remove_record(&mut self, id: u32) -> Result<()> {
        before_edit(&self.lua, &self.context, id, true)?;
        self.context.remove_record(id)
    }
}
