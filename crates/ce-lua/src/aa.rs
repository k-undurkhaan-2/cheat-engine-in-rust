use super::*;
use ce_aa::{ActivationHandle, ActivationInfo, ActivationState, Diagnostic, Engine};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone)]
pub(crate) struct Coordinator {
    engine: Arc<Mutex<Engine>>,
    records: Arc<Mutex<BTreeMap<u32, ActivationHandle>>>,
    busy: Arc<Mutex<BTreeSet<u32>>>,
    cleaning: Arc<std::sync::atomic::AtomicBool>,
}
impl Coordinator {
    fn new(context: &ScriptContext) -> Self {
        Self {
            engine: Arc::new(Mutex::new(Engine::new(
                context.memory.clone(),
                context.symbols.clone(),
            ))),
            records: Arc::default(),
            busy: Arc::default(),
            cleaning: Arc::default(),
        }
    }
}
#[derive(Clone)]
struct DisableInfo(ActivationHandle);
impl mlua::UserData for DisableInfo {}
struct Expansion {
    text: String,
    origins: Vec<usize>,
}
impl Expansion {
    fn diagnostic(&self, mut error: Diagnostic) -> Error {
        error.line = self
            .origins
            .get(error.line.saturating_sub(1))
            .copied()
            .unwrap_or(error.line);
        Error::Script(error.to_string())
    }
}
fn coordinator(lua: &Lua) -> mlua::Result<Coordinator> {
    lua.app_data_ref::<Coordinator>()
        .map(|v| v.clone())
        .ok_or_else(|| lua_error("AA coordinator unavailable"))
}
fn expand(lua: &Lua, source: &str, enable: bool, syntaxcheck: bool) -> Result<Expansion> {
    let selected = ce_aa::section(source, enable).map_err(|e| Error::Script(e.to_string()))?;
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
            origins: Vec::new(),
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
            let result = lua.load(&code).set_name("AA Lua block").eval::<Value>()?;
            match result {
                Value::Nil => (),
                Value::String(text) => {
                    let text = text.to_str()?;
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
            let marker = line.trim().to_ascii_lowercase();
            if matches!(marker.as_str(), "{$lua}" | "{$asm}") {
                if lua_mode {
                    flush(&mut block, first, &mut expansion)?;
                }
                lua_mode = marker == "{$lua}";
                first = index + 2;
                expansion.text.push('\n');
                expansion.origins.push(index + 1);
            } else if lua_mode {
                block.push_str(line);
                block.push('\n');
                expansion.text.push('\n');
                expansion.origins.push(index + 1);
            } else {
                expansion.text.push_str(line);
                expansion.text.push('\n');
                expansion.origins.push(index + 1);
            }
        }
        if lua_mode {
            flush(&mut block, first, &mut expansion)?;
        }
        Ok(expansion)
    })();
    // Restore even after a Lua error. Checks intentionally execute Lua and are not side-effect-free.
    let restored = lua.globals().set("syntaxcheck", previous);
    let output = result.map_err(|e| Error::Script(e.to_string()))?;
    restored.map_err(|e| Error::Script(e.to_string()))?;
    Ok(output)
}
fn enable(lua: &Lua, context: &ScriptContext, source: &str) -> Result<ActivationHandle> {
    let state = coordinator(lua).map_err(|e| Error::Script(e.to_string()))?;
    if state.cleaning.load(std::sync::atomic::Ordering::Acquire) {
        return Err(invalid("cannot enable scripts during session cleanup"));
    }
    let expanded = expand(lua, source, true, false)?;
    state
        .engine
        .lock()
        .map_err(|_| invalid("AA lock"))?
        .enable(source, &expanded.text, &context.cancel)
        .map_err(|e| expanded.diagnostic(e))
}
fn disable(lua: &Lua, context: &ScriptContext, handle: ActivationHandle) -> Result<()> {
    let state = coordinator(lua).map_err(|e| Error::Script(e.to_string()))?;
    let (source, recovering) = {
        let engine = state.engine.lock().map_err(|_| invalid("AA lock"))?;
        (
            engine
                .source(handle)
                .map_err(|e| Error::Script(e.to_string()))?,
            engine
                .list()
                .iter()
                .any(|s| s.handle == handle && s.state == ActivationState::RecoveryRequired),
        )
    };
    let Some(source) = source else {
        return Ok(());
    };
    let cleanup = Cancellation::default();
    context.cancel.with_override(&cleanup, || {
        let has_disable = source
            .lines()
            .any(|s| s.trim().eq_ignore_ascii_case("[disable]"));
        let expanded = if context.memory.is_alive() && !recovering && has_disable {
            Some(expand(lua, &source, false, false)?)
        } else {
            None
        };
        state
            .engine
            .lock()
            .map_err(|_| invalid("AA lock"))?
            .disable(handle, expanded.as_ref().map(|s| s.text.as_str()), &cleanup)
            .map_err(|e| {
                expanded
                    .as_ref()
                    .map_or_else(|| Error::Script(e.to_string()), |s| s.diagnostic(e.clone()))
            })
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
            let result = enable(lua, context, &source);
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
pub(crate) fn register(lua: &Lua, context: ScriptContext) -> mlua::Result<()> {
    lua.set_app_data(Coordinator::new(&context));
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
    let expanded = expand(lua, text, enabling, true)?;
    let state = coordinator(lua).map_err(|e| Error::Script(e.to_string()))?;
    let mut engine = state.engine.lock().map_err(|_| invalid("AA lock"))?;
    if !enabling && let Some(active) = engine.list().into_iter().find(|a| a.source == text) {
        return engine
            .check_disable(active.handle, &expanded.text, &context.cancel)
            .map_err(|e| expanded.diagnostic(e));
    }
    engine
        .check(&expanded.text, &context.cancel)
        .map_err(|e| expanded.diagnostic(e))
}
impl LuaRuntime {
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
        disable(&self.lua, &self.context, handle)?;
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
            self.context
                .active_scripts
                .lock()
                .map_err(|_| invalid("script state lock"))?
                .remove(&id);
        }
        Ok(())
    }
    pub fn aa_list(&self) -> Result<Vec<ActivationInfo>> {
        Ok(coordinator(&self.lua)
            .map_err(|e| Error::Script(e.to_string()))?
            .engine
            .lock()
            .map_err(|_| invalid("AA lock"))?
            .list())
    }
    pub fn cleanup(&mut self) -> Result<()> {
        let state = coordinator(&self.lua).map_err(|e| Error::Script(e.to_string()))?;
        state
            .cleaning
            .store(true, std::sync::atomic::Ordering::Release);
        let result = (|| {
            let mut records = self.aa_list()?;
            records.reverse();
            for record in records {
                self.aa_disable(record.handle.id)?;
            }
            self.clear_timers();
            scans::cleanup(&self.scans, true);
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
