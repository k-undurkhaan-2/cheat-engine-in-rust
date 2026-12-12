mod aa;
pub use aa::SourceOrigin;
#[cfg(test)]
mod aa_tests;
mod objects;
mod pointers;
mod scans;
mod snapshots;
mod table_api;
mod version;
pub use version::*;
#[cfg(all(test, windows))]
mod tests;
use ce_core::*;
use mlua::{Function, HookTriggers, Lua, MultiValue, Value, VmState};
use objects::*;
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

fn lua_error(error: impl std::fmt::Display) -> mlua::Error {
    mlua::Error::RuntimeError(error.to_string())
}
fn address(context: &ScriptContext, value: Value) -> mlua::Result<u64> {
    match value {
        Value::Integer(v) => Ok(v as u64),
        Value::String(s) => context.resolve(s.to_str()?.as_ref()).map_err(lua_error),
        _ => Err(lua_error("address must be an integer or symbol expression")),
    }
}
fn integer(value: Value) -> mlua::Result<i64> {
    match value {
        Value::Integer(v) => Ok(v),
        Value::Number(v) if v.fract() == 0.0 && v.abs() <= 9_007_199_254_740_992.0 => Ok(v as i64),
        _ => Err(lua_error("expected integer")),
    }
}
fn value_text(value: Value) -> mlua::Result<String> {
    match value {
        Value::String(s) => Ok(s.to_str()?.to_string()),
        Value::Integer(v) => Ok(v.to_string()),
        Value::Number(v) => Ok(v.to_string()),
        _ => Err(lua_error("expected numeric value or string")),
    }
}

pub struct LuaRuntime {
    scans: scans::Registry,
    lua: Lua,
    context: ScriptContext,
    timers: Arc<Mutex<Vec<Timer>>>,
}
impl LuaRuntime {
    pub fn new(context: ScriptContext) -> Result<Self> {
        Self::with_aa_executor(context, Arc::new(ce_native::NativeAaExecutor::default()))
    }
    pub fn with_aa_executor(
        context: ScriptContext,
        executor: Arc<dyn ce_aa::AaExecutor>,
    ) -> Result<Self> {
        let runtime = Self {
            scans: Arc::default(),
            lua: Lua::new(),
            context,
            timers: Arc::default(),
        };
        runtime
            .register(executor)
            .map_err(|e| Error::Script(e.to_string()))?;
        Ok(runtime)
    }
    fn register(&self, executor: Arc<dyn ce_aa::AaExecutor>) -> mlua::Result<()> {
        let lua = &self.lua;
        snapshots::register(lua, self.context.clone())?;
        scans::register(lua, self.context.clone(), self.scans.clone())?;
        pointers::register(lua, self.context.clone())?;
        table_api::register(lua, self.context.clone())?;
        aa::register(lua, self.context.clone(), executor)?;
        let cer: mlua::Table = lua.globals().get("cer")?;
        cer.set(
            "runtime",
            lua.create_function(|lua, ()| snapshots::to_lua(lua, runtime_info()))?,
        )?;
        let globals = lua.globals();
        let ctx = self.context.clone();
        lua.set_global_hook(
            HookTriggers::new().every_nth_instruction(10000),
            move |_, _| {
                ctx.check().map_err(lua_error)?;
                Ok(VmState::Continue)
            },
        )?;
        let ctx = self.context.clone();
        globals.set(
            "print",
            lua.create_function(move |lua, args: MultiValue| {
                let tostring: Function = lua.globals().get("tostring")?;
                let strings = args
                    .into_iter()
                    .map(|v| tostring.call::<String>(v))
                    .collect::<mlua::Result<Vec<_>>>()?;
                ctx.log(strings.join("\t"));
                Ok(())
            })?,
        )?;
        for (name, ty) in [
            ("readByte", ValueType::U8),
            ("readShortInteger", ValueType::U8),
            ("readSmallInteger", ValueType::U16),
            ("readInteger", ValueType::U32),
            ("readQword", ValueType::U64),
            ("readFloat", ValueType::F32),
            ("readDouble", ValueType::F64),
        ] {
            let ctx = self.context.clone();
            globals.set(
                name,
                lua.create_function(move |_, (addr, signed): (Value, Option<bool>)| {
                    ctx.cancel.check().map_err(lua_error)?;
                    let addr = address(&ctx, addr)?;
                    let width = ty.width().expect("numeric width");
                    let mut bytes = [0_u8; 8];
                    if read_exact(&*ctx.memory, addr, &mut bytes[..width]).is_err() {
                        return Ok(Value::Nil);
                    }
                    if ty == ValueType::F32 {
                        return Ok(Value::Number(f32::from_le_bytes(
                            bytes[..4].try_into().expect("width"),
                        ) as f64));
                    }
                    if ty == ValueType::F64 {
                        return Ok(Value::Number(f64::from_le_bytes(bytes)));
                    }
                    let raw = u64::from_le_bytes(bytes);
                    let value = if signed.unwrap_or(false) && width < 8 {
                        ((raw << (64 - width * 8)) as i64) >> (64 - width * 8)
                    } else {
                        raw as i64
                    };
                    Ok(Value::Integer(value))
                })?,
            )?;
        }
        for (name, ty) in [
            ("writeByte", ValueType::U8),
            ("writeShortInteger", ValueType::U8),
            ("writeSmallInteger", ValueType::U16),
            ("writeInteger", ValueType::U32),
            ("writeQword", ValueType::U64),
            ("writeFloat", ValueType::F32),
            ("writeDouble", ValueType::F64),
        ] {
            let ctx = self.context.clone();
            globals.set(
                name,
                lua.create_function(move |_, (addr, value): (Value, Value)| {
                    ctx.cancel.check().map_err(lua_error)?;
                    let addr = address(&ctx, addr)?;
                    let bytes = if matches!(ty, ValueType::F32 | ValueType::F64) {
                        ty.encode(&value_text(value)?).map_err(lua_error)?
                    } else {
                        let v = integer(value)?;
                        let width = ty.width().expect("numeric width");
                        if width < 8
                            && (v < -(1_i64 << (width * 8 - 1))
                                || v > (((1_u64 << (width * 8)) - 1) as i64))
                        {
                            return Err(lua_error("integer outside destination range"));
                        }
                        v.to_le_bytes()[..width].to_vec()
                    };
                    Ok(write_exact(&*ctx.memory, addr, &bytes, false).is_ok())
                })?,
            )?;
        }
        let ctx = self.context.clone();
        globals.set(
            "readPointer",
            lua.create_function(move |_, addr: Value| {
                Ok(read_pointer(&*ctx.memory, address(&ctx, addr)?)
                    .ok()
                    .map(|v| v as i64))
            })?,
        )?;
        let ctx = self.context.clone();
        globals.set(
            "writePointer",
            lua.create_function(move |_, (addr, value): (Value, i64)| {
                Ok(write_exact(
                    &*ctx.memory,
                    address(&ctx, addr)?,
                    &value.to_le_bytes()[..ctx.memory.pointer_width()],
                    false,
                )
                .is_ok())
            })?,
        )?;
        let ctx = self.context.clone();
        globals.set(
            "readBytes",
            lua.create_function(
                move |lua, (addr, count, as_table): (Value, usize, Option<bool>)| {
                    if count > 16 * 1024 * 1024 {
                        return Err(lua_error("readBytes limit is 16 MiB"));
                    }
                    let mut bytes = vec![0; count];
                    if read_exact(&*ctx.memory, address(&ctx, addr)?, &mut bytes).is_err() {
                        return Ok(MultiValue::from_vec(vec![Value::Nil]));
                    }
                    if as_table.unwrap_or(false) {
                        Ok(MultiValue::from_vec(vec![Value::Table(
                            lua.create_sequence_from(bytes)?,
                        )]))
                    } else {
                        Ok(MultiValue::from_vec(
                            bytes
                                .into_iter()
                                .map(|b| Value::Integer(b as i64))
                                .collect(),
                        ))
                    }
                },
            )?,
        )?;
        let ctx = self.context.clone();
        globals.set(
            "writeBytes",
            lua.create_function(move |_, mut args: MultiValue| {
                let addr = address(
                    &ctx,
                    args.pop_front()
                        .ok_or_else(|| lua_error("missing address"))?,
                )?;
                let bytes = if let Some(Value::Table(table)) = args.front() {
                    table
                        .clone()
                        .sequence_values::<u8>()
                        .collect::<mlua::Result<Vec<_>>>()?
                } else {
                    args.into_iter()
                        .map(|v| u8::try_from(integer(v)?).map_err(lua_error))
                        .collect::<mlua::Result<Vec<_>>>()?
                };
                Ok(write_exact(&*ctx.memory, addr, &bytes, false).is_ok())
            })?,
        )?;
        let ctx = self.context.clone();
        globals.set(
            "readString",
            lua.create_function(
                move |_, (addr, max, wide): (Value, Option<usize>, Option<bool>)| {
                    let addr = address(&ctx, addr)?;
                    let max = max.unwrap_or(6000);
                    if max > 1024 * 1024 {
                        return Err(lua_error("string limit is 1 Mi characters"));
                    }
                    let unit = if wide.unwrap_or(false) { 2 } else { 1 };
                    let mut bytes = Vec::new();
                    for i in 0..max {
                        ctx.cancel.check().map_err(lua_error)?;
                        let mut value = [0_u8; 2];
                        if read_exact(&*ctx.memory, addr + (i * unit) as u64, &mut value[..unit])
                            .is_err()
                        {
                            return Ok(None);
                        }
                        if value[..unit].iter().all(|v| *v == 0) {
                            break;
                        }
                        bytes.extend_from_slice(&value[..unit]);
                    }
                    Ok(Some(
                        if unit == 2 {
                            ValueType::Utf16
                        } else {
                            ValueType::Utf8
                        }
                        .format(&bytes),
                    ))
                },
            )?,
        )?;
        let ctx = self.context.clone();
        globals.set(
            "writeString",
            lua.create_function(
                move |_, (addr, text, wide): (Value, String, Option<bool>)| {
                    let bytes = if wide.unwrap_or(false) {
                        ValueType::Utf16
                    } else {
                        ValueType::Utf8
                    }
                    .encode(&text)
                    .map_err(lua_error)?;
                    Ok(write_exact(&*ctx.memory, address(&ctx, addr)?, &bytes, false).is_ok())
                },
            )?,
        )?;
        for (name, safe) in [("getAddress", false), ("getAddressSafe", true)] {
            let ctx = self.context.clone();
            globals.set(
                name,
                lua.create_function(move |_, addr: Value| match address(&ctx, addr) {
                    Ok(v) => Ok(Some(v as i64)),
                    Err(_) if safe => Ok(None),
                    Err(e) => Err(e),
                })?,
            )?;
        }
        let ctx = self.context.clone();
        globals.set(
            "registerSymbol",
            lua.create_function(move |_, (name, addr, _): (String, Value, Option<bool>)| {
                let addr = address(&ctx, addr)?;
                ctx.symbols
                    .write()
                    .map_err(lua_error)?
                    .insert(name.to_ascii_lowercase(), addr);
                Ok(())
            })?,
        )?;
        let ctx = self.context.clone();
        globals.set(
            "unregisterSymbol",
            lua.create_function(move |_, name: String| {
                ctx.symbols
                    .write()
                    .map_err(lua_error)?
                    .remove(&name.to_ascii_lowercase());
                Ok(())
            })?,
        )?;
        let ctx = self.context.clone();
        globals.set(
            "getAddressList",
            lua.create_function(move |_, ()| Ok(AddressList(ctx.clone())))?,
        )?;
        let ctx = self.context.clone();
        globals.set(
            "getOpenedProcessID",
            lua.create_function(move |_, ()| Ok(ctx.memory.pid()))?,
        )?;
        let ctx = self.context.clone();
        globals.set(
            "targetIs64Bit",
            lua.create_function(move |_, ()| Ok(ctx.memory.pointer_width() == 8))?,
        )?;
        let ctx = self.context.clone();
        globals.set(
            "sleep",
            lua.create_function(move |_, millis: u64| {
                let until = Instant::now()
                    .checked_add(Duration::from_millis(millis))
                    .ok_or_else(|| lua_error("sleep overflow"))?;
                while Instant::now() < until {
                    ctx.check().map_err(lua_error)?;
                    std::thread::sleep(
                        until
                            .saturating_duration_since(Instant::now())
                            .min(Duration::from_millis(10)),
                    );
                }
                Ok(())
            })?,
        )?;
        globals.set(
            "getTickCount",
            lua.create_function(|_, ()| Ok(ce_core::monotonic_millis()))?,
        )?;
        let timers = self.timers.clone();
        globals.set(
            "createTimer",
            lua.create_function(move |_, args: MultiValue| {
                let mut args = args.into_iter();
                let first = args.next().unwrap_or(Value::Nil);
                let second = args.next().unwrap_or(Value::Nil);
                let (interval, enabled, callback, once) = match (first, second) {
                    (Value::Integer(delay), Value::Function(f)) if delay > 0 => {
                        (Duration::from_millis(delay as u64), true, Some(f), true)
                    }
                    (Value::Nil, Value::Boolean(enabled)) => {
                        (Duration::from_millis(100), enabled, None, false)
                    }
                    (Value::Nil, Value::Nil) => (Duration::from_millis(100), true, None, false),
                    _ => {
                        return Err(lua_error(
                            "createTimer expects (nil, enabled) or (delay_ms, callback)",
                        ));
                    }
                };
                let timer = Timer(Arc::new(Mutex::new(TimerState {
                    interval,
                    next: Instant::now() + interval,
                    enabled,
                    callback,
                    destroyed: false,
                    once,
                })));
                timers.lock().map_err(lua_error)?.push(timer.clone());
                Ok(timer)
            })?,
        )?;
        let ctx = self.context.clone();
        globals.set(
            "AOBScan",
            lua.create_function(
                move |_,
                      (pattern, flags, alignment_type, alignment): (
                    String,
                    Option<String>,
                    Option<u32>,
                    Option<String>,
                )| {
                    let mut options = ScanOptions::default();
                    let flags = flags.unwrap_or_default();
                    let chars: Vec<_> = flags.chars().collect();
                    if chars.len() % 2 != 0 {
                        return Err(lua_error("invalid AOB protection flags"));
                    }
                    for pair in chars.as_chunks::<2>().0 {
                        let value = match pair[0] {
                            '+' => Some(true),
                            '-' => Some(false),
                            '*' => None,
                            _ => return Err(lua_error("invalid AOB protection flags")),
                        };
                        match pair[1].to_ascii_uppercase() {
                            'W' => options.writable = value,
                            'X' => options.executable = value,
                            _ => {
                                return Err(lua_error(
                                    "only W and X protection flags are supported",
                                ));
                            }
                        }
                    }
                    if alignment_type.unwrap_or(0) == 1 {
                        options.alignment = Some(
                            usize::from_str_radix(alignment.as_deref().unwrap_or("1"), 16)
                                .map_err(lua_error)?,
                        );
                    } else if alignment_type.unwrap_or(0) != 0 {
                        return Err(lua_error(
                            "only no-alignment and divisible-alignment scans are supported",
                        ));
                    }
                    let mut scan = ScanSession::new(ctx.memory.clone(), ValueType::Bytes, options);
                    let stats = scan
                        .first(ScanQuery::exact(pattern), &ctx.cancel)
                        .map_err(lua_error)?;
                    if !stats.complete {
                        return Err(lua_error(
                            "AOBScan could not read all selected memory; results are incomplete",
                        ));
                    }
                    if stats.matches == 0 {
                        return Ok(None);
                    }
                    if stats.matches > 100000 {
                        return Err(lua_error(
                            "AOBScan exceeds 100000 results; use the paginated scanner",
                        ));
                    }
                    let values = scan
                        .page(0, stats.matches as usize)
                        .map_err(lua_error)?
                        .into_iter()
                        .map(|r| format!("{:X}", r.address))
                        .collect();
                    Ok(Some(StringList(Arc::new(Mutex::new(Some(values))))))
                },
            )?,
        )?;
        for (name, value) in [
            ("vtByte", 0),
            ("vtWord", 1),
            ("vtDword", 2),
            ("vtQword", 3),
            ("vtSingle", 4),
            ("vtDouble", 5),
            ("vtString", 6),
            ("vtByteArray", 8),
        ] {
            globals.set(name, value)?;
        }
        globals.set("syntaxcheck", false)?;
        for name in [
            "createForm",
            "createThread",
            "debugProcess",
            "allocateMemory",
            "executeCodeEx",
            "openProcess",
        ] {
            globals.set(
                name,
                lua.create_function(move |_, _: MultiValue| {
                    Err::<Value, _>(lua_error(format!("unsupported Lua API: {name}")))
                })?,
            )?;
        }
        Ok(())
    }
}
impl ScriptRuntime for LuaRuntime {
    fn execute(&mut self, source: &str, name: &str) -> Result<()> {
        self.context.check()?;
        let result = (|| -> mlua::Result<()> {
            self.lua.load(source).set_name(name).exec()?;
            loop {
                self.context.check().map_err(lua_error)?;
                let timers = {
                    let mut timers = self.timers.lock().map_err(lua_error)?;
                    timers.retain(|t| t.0.lock().is_ok_and(|s| !s.destroyed));
                    timers.clone()
                };
                let mut active = false;
                for timer in timers {
                    let callback = {
                        let mut state = timer.0.lock().map_err(lua_error)?;
                        if !state.destroyed && state.enabled && state.callback.is_some() {
                            active = true;
                            if state.next <= Instant::now() {
                                state.next = Instant::now() + state.interval;
                                Some((state.callback.clone().expect("callback"), state.once))
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    };
                    if let Some((callback, once)) = callback {
                        callback.call::<()>(timer.clone())?;
                        if once {
                            let mut state = timer.0.lock().map_err(lua_error)?;
                            state.destroyed = true;
                            state.callback = None;
                        }
                    }
                }
                if !active {
                    break;
                }
                let wait = self
                    .timers
                    .lock()
                    .map_err(lua_error)?
                    .iter()
                    .filter_map(|t| {
                        let state = t.0.lock().ok()?;
                        if state.enabled && !state.destroyed && state.callback.is_some() {
                            Some(state.next.saturating_duration_since(Instant::now()))
                        } else {
                            None
                        }
                    })
                    .min()
                    .unwrap_or(Duration::from_millis(10))
                    .min(Duration::from_millis(10));
                std::thread::sleep(wait);
            }
            Ok(())
        })();
        if result.is_err() {
            self.clear_timers();
        }
        scans::cleanup(&self.scans, false);
        result.map_err(|e| {
            if self.context.cancel.is_cancelled() {
                Error::Cancelled
            } else if !self.context.memory.is_alive() {
                Error::ProcessExited
            } else {
                Error::Script(e.to_string())
            }
        })
    }
}
impl LuaRuntime {
    pub fn table_batch(&mut self, request: &TableBatchRequest) -> Result<TableBatchReport> {
        let report = table_api::batch(&self.lua, &self.context, request)?;
        self.execute("", "CT batch timers")?;
        Ok(report)
    }
    fn clear_timers(&self) {
        if let Ok(mut timers) = self.timers.lock() {
            for timer in timers.drain(..) {
                if let Ok(mut state) = timer.0.lock() {
                    state.callback = None;
                    state.destroyed = true;
                }
            }
        }
    }
}
impl Drop for LuaRuntime {
    fn drop(&mut self) {
        scans::cleanup(&self.scans, true);
        self.clear_timers();
    }
}
