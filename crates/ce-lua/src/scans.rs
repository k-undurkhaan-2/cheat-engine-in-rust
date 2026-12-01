use super::*;
use mlua::{AnyUserData, MetaMethod, UserData, UserDataFields, UserDataMethods};
use std::{
    sync::{Weak, atomic::Ordering},
    thread::JoinHandle,
};

type Completion = (Option<ScanSession>, Result<ScanStats>);
pub(crate) type Registry = Arc<Mutex<Vec<Weak<Mutex<ScanState>>>>>;
pub(crate) struct ScanState {
    context: ScriptContext,
    session: Option<ScanSession>,
    worker: Option<JoinHandle<Completion>>,
    cancel: Cancellation,
    progress: Arc<ScanProgress>,
    destroyed: bool,
    error: Option<String>,
}
impl ScanState {
    fn check(&self) -> mlua::Result<()> {
        if self.destroyed {
            Err(lua_error("MemScan is destroyed"))
        } else {
            Ok(())
        }
    }
    fn finish(&mut self) -> mlua::Result<()> {
        self.check()?;
        if let Some(worker) = self.worker.take() {
            let (session, result) = worker
                .join()
                .map_err(|_| lua_error("scan worker panicked"))?;
            self.session = session;
            self.error = result.err().map(|e| e.to_string());
        }
        if let Some(error) = &self.error {
            return Err(lua_error(error));
        }
        Ok(())
    }
    fn cleanup(&mut self) {
        if self.worker.is_some() {
            self.cancel.cancel();
            let _ = self.finish();
        }
    }
    fn start(
        &mut self,
        first: Option<(ValueType, ScanOptions)>,
        query: ScanQuery,
    ) -> mlua::Result<()> {
        self.check()?;
        if self.worker.as_ref().is_some_and(|w| !w.is_finished()) {
            return Err(lua_error("scan is still running; call waitTillDone"));
        }
        if self.worker.is_some() {
            self.finish()?;
        }
        if first.is_none() && self.session.is_none() {
            return Err(lua_error("nextScan requires a successful firstScan"));
        }
        let previous = self.session.take();
        let context = self.context.clone();
        self.cancel = context.cancel.child();
        let cancel = self.cancel.clone();
        self.error = None;
        let progress = Arc::new(ScanProgress::default());
        self.progress = progress.clone();
        self.worker = Some(std::thread::spawn(move || {
            if let Some((ty, options)) = first {
                let mut scan = ScanSession::new(context.memory, ty, options);
                scan.progress = progress;
                let result = scan.first(query, &cancel);
                if result.is_ok() {
                    (Some(scan), result)
                } else {
                    (previous, result)
                }
            } else {
                let mut scan = previous.expect("checked previous scan");
                scan.progress = progress;
                let result = scan.next(query, &cancel);
                (Some(scan), result)
            }
        }));
        Ok(())
    }
}
impl Drop for ScanState {
    fn drop(&mut self) {
        self.cleanup();
    }
}
pub(crate) fn cleanup(registry: &Registry, destroy: bool) {
    if let Ok(mut objects) = registry.lock() {
        objects.retain(|object| {
            let Some(object) = object.upgrade() else {
                return false;
            };
            if let Ok(mut state) = object.lock() {
                if state.worker.as_ref().is_some_and(|w| w.is_finished()) {
                    let _ = state.finish();
                } else {
                    state.cleanup();
                }
                if destroy {
                    state.session = None;
                    state.destroyed = true;
                }
            }
            true
        });
    }
}
#[derive(Clone)]
struct MemScan(Arc<Mutex<ScanState>>);
fn args(values: MultiValue) -> Vec<Value> {
    let mut values = values.into_vec();
    if matches!(values.first(), Some(Value::UserData(_))) {
        values.remove(0);
    }
    values
}
fn int(values: &[Value], i: usize, default: i64) -> mlua::Result<i64> {
    values
        .get(i)
        .filter(|v| !matches!(v, Value::Nil))
        .map_or(Ok(default), |v| integer(v.clone()))
}
fn flag(values: &[Value], i: usize, default: bool) -> mlua::Result<bool> {
    match values.get(i) {
        None | Some(Value::Nil) => Ok(default),
        Some(Value::Boolean(v)) => Ok(*v),
        _ => Err(lua_error("expected boolean scan flag")),
    }
}
fn text(values: &[Value], i: usize) -> mlua::Result<String> {
    values
        .get(i)
        .filter(|v| !matches!(v, Value::Nil))
        .map_or(Ok(String::new()), |v| value_text(v.clone()))
}
fn mode(n: i64) -> mlua::Result<ScanMode> {
    [
        ScanMode::Unknown,
        ScanMode::Exact,
        ScanMode::Range,
        ScanMode::GreaterThan,
        ScanMode::LessThan,
        ScanMode::Increased,
        ScanMode::IncreasedBy,
        ScanMode::Decreased,
        ScanMode::DecreasedBy,
        ScanMode::Changed,
        ScanMode::Unchanged,
    ]
    .get(n as usize)
    .copied()
    .ok_or_else(|| lua_error("unsupported scan option"))
}
fn ty(n: i64, unicode: bool) -> mlua::Result<ValueType> {
    match n {
        0 => Ok(ValueType::U8),
        1 => Ok(ValueType::U16),
        2 => Ok(ValueType::U32),
        3 => Ok(ValueType::U64),
        4 => Ok(ValueType::F32),
        5 => Ok(ValueType::F64),
        6 => Ok(if unicode {
            ValueType::Utf16
        } else {
            ValueType::Utf8
        }),
        8 => Ok(ValueType::Bytes),
        _ => Err(lua_error("unsupported scan value type")),
    }
}
fn query(
    values: &[Value],
    ty: ValueType,
    round: usize,
    value: usize,
    hexadecimal: usize,
) -> mlua::Result<ScanQuery> {
    let mode = mode(int(values, 0, 1)?)?;
    let convert = |mut input: String| -> mlua::Result<String> {
        if flag(values, hexadecimal, false)?
            && ty.width().is_some()
            && !matches!(ty, ValueType::F32 | ValueType::F64)
            && !input.is_empty()
            && !input.starts_with("0x")
        {
            input = format!("0x{input}");
        }
        Ok(input)
    };
    let rounding = if matches!(ty, ValueType::F32 | ValueType::F64) {
        match int(values, round, 0)? {
            0 => FloatMatchMode::Rounded,
            1 => FloatMatchMode::ExtremeRounded,
            2 => FloatMatchMode::Truncated,
            _ => return Err(lua_error("unsupported rounding type")),
        }
    } else {
        FloatMatchMode::Native
    };
    Ok(ScanQuery {
        mode,
        value: convert(text(values, value)?)?,
        upper: (mode == ScanMode::Range)
            .then(|| convert(text(values, value + 1)?))
            .transpose()?,
        epsilon: 0.0,
        rounding,
    })
}
pub(crate) fn protection(text: &str, options: &mut ScanOptions) -> mlua::Result<()> {
    if !text.len().is_multiple_of(2) || !text.is_ascii() {
        return Err(lua_error("invalid protection flags"));
    }
    for pair in text.as_bytes().as_chunks::<2>().0 {
        let value = match pair[0] {
            b'+' => Some(true),
            b'-' => Some(false),
            b'*' => None,
            _ => return Err(lua_error("protection flags require +, - or *")),
        };
        match pair[1].to_ascii_uppercase() {
            b'W' => options.writable = value,
            b'X' => options.executable = value,
            b'C' => options.copy_on_write = value,
            _ => return Err(lua_error("protection flag must be W, X or C")),
        }
    }
    Ok(())
}
impl UserData for MemScan {
    fn add_fields<F: UserDataFields<Self>>(fields: &mut F) {
        fields.add_field_method_get("firstScan", |lua, this| {
            let this = this.clone();
            lua.create_function(move |_, values: MultiValue| {
                let v = args(values);
                if v.len() < 10 || v.len() > 14 {
                    return Err(lua_error(
                        "firstScan requires its parameterized CE signature",
                    ));
                }
                let mut state = this.0.lock().map_err(lua_error)?;
                let ty = ty(int(&v, 1, 2)?, flag(&v, 12, false)?)?;
                if matches!(ty, ValueType::Utf8 | ValueType::Utf16) && !flag(&v, 13, true)? {
                    return Err(lua_error("case-insensitive string scans are unsupported"));
                }
                let mut options = ScanOptions {
                    start: address(&state.context, v[5].clone())?,
                    end: address(&state.context, v[6].clone())?.saturating_add(1),
                    ..Default::default()
                };
                protection(&text(&v, 7)?, &mut options)?;
                match int(&v, 8, 0)? {
                    0 => options.alignment = Some(1),
                    1 => {
                        let parameter = text(&v, 9)?;
                        options.alignment = Some(if parameter.is_empty() {
                            1
                        } else {
                            usize::from_str_radix(
                                parameter.strip_prefix("0x").unwrap_or(&parameter),
                                16,
                            )
                            .map_err(lua_error)?
                        });
                    }
                    2 => {
                        options.alignment = Some(1);
                        options.address_suffix = Some(text(&v, 9)?);
                    }
                    _ => return Err(lua_error("unsupported alignment type")),
                }
                state.start(Some((ty, options)), query(&v, ty, 2, 3, 10)?)
            })
        });
        fields.add_field_method_get("nextScan", |lua, this| {
            let this = this.clone();
            lua.create_function(move |_, values: MultiValue| {
                let v = args(values);
                if v.len() < 4 || v.len() > 10 {
                    return Err(lua_error(
                        "nextScan requires its parameterized CE signature",
                    ));
                }
                if flag(&v, 8, false)? || !text(&v, 9)?.is_empty() {
                    return Err(lua_error(
                        "percentage and named saved scans are unsupported",
                    ));
                }
                let mut state = this.0.lock().map_err(lua_error)?;
                if state.worker.as_ref().is_some_and(|w| w.is_finished()) {
                    state.finish()?;
                }
                let ty = state
                    .session
                    .as_ref()
                    .ok_or_else(|| lua_error("wait for firstScan before nextScan"))?
                    .value_type;
                if matches!(ty, ValueType::Utf8 | ValueType::Utf16)
                    && (!flag(&v, 7, true)?
                        || flag(&v, 6, ty == ValueType::Utf16)? != (ty == ValueType::Utf16))
                {
                    return Err(lua_error("rescan string encoding/case must match"));
                }
                state.start(None, query(&v, ty, 1, 2, 4)?)
            })
        });
        for name in ["waitTillDone", "newScan", "destroy", "getProgress"] {
            fields.add_field_method_get(name, move |lua, this| {
                let this = this.clone(); lua.create_function(move |lua, _: MultiValue| {
                    let mut s = this.0.lock().map_err(lua_error)?; s.check()?;
                    match name {
                        "waitTillDone" => { s.finish()?; Ok(Value::Nil) }
                        "newScan" | "destroy" => { s.cleanup(); s.session = None; s.error = None; s.destroyed = name == "destroy"; Ok(Value::Nil) }
                        _ => {
                            if s.worker.as_ref().is_some_and(|w| w.is_finished()) { s.finish()?; }
                            snapshots::to_lua(lua, serde_json::json!({"TotalAddressesToScan":s.progress.total_bytes.load(Ordering::Relaxed),"CurrentlyScanned":s.progress.completed_bytes.load(Ordering::Relaxed),"ResultsFound":s.session.as_ref().and_then(ScanSession::stats).map_or(0,|stats|stats.matches),"running":s.worker.is_some()}))
                        }
                    }
                })
            });
        }
    }
}

struct FoundState {
    scan: MemScan,
    view: Option<ScanView>,
    destroyed: bool,
    cache: Option<(u64, Vec<ScanSample>)>,
}
#[derive(Clone)]
struct FoundList(Arc<Mutex<FoundState>>);
impl FoundList {
    fn count(&self) -> mlua::Result<u64> {
        let state = self.0.lock().map_err(lua_error)?;
        if state.destroyed {
            return Err(lua_error("FoundList is destroyed"));
        }
        Ok(state
            .view
            .as_ref()
            .ok_or_else(|| lua_error("initialize FoundList first"))?
            .stats()
            .matches)
    }
    fn get(&self, index: u64, value: bool) -> mlua::Result<String> {
        let mut s = self.0.lock().map_err(lua_error)?;
        if s.destroyed {
            return Err(lua_error("FoundList is destroyed"));
        }
        let view = s
            .view
            .as_ref()
            .ok_or_else(|| lua_error("initialize FoundList first"))?;
        if index >= view.stats().matches {
            return Err(lua_error("FoundList index out of range"));
        }
        if s.cache
            .as_ref()
            .is_none_or(|(start, rows)| index < *start || index - *start >= rows.len() as u64)
        {
            let count = (1024 * 1024 / view.metadata().width.max(1)).clamp(1, 256);
            s.cache = Some((index, view.raw_page(index, count).map_err(lua_error)?));
        }
        let (start, rows) = s.cache.as_ref().unwrap();
        let sample = &rows[(index - *start) as usize];
        Ok(if value {
            sample.value_type.format(&sample.bytes)
        } else {
            format!("{:X}", sample.address)
        })
    }
}
#[derive(Clone)]
struct FoundValues(FoundList, bool);
impl UserData for FoundValues {
    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        methods.add_meta_method(MetaMethod::Index, |_, s, index: u64| s.0.get(index, s.1));
    }
}
impl UserData for FoundList {
    fn add_fields<F: UserDataFields<Self>>(fields: &mut F) {
        fields.add_field_method_get("Count", |_, s| s.count());
        fields.add_field_method_get("Complete", |_, s| {
            let state = s.0.lock().map_err(lua_error)?;
            if state.destroyed {
                return Err(lua_error("FoundList is destroyed"));
            }
            Ok(state
                .view
                .as_ref()
                .ok_or_else(|| lua_error("initialize FoundList first"))?
                .stats()
                .complete)
        });
        fields.add_field_method_get("Stats", |lua, s| {
            let state = s.0.lock().map_err(lua_error)?;
            if state.destroyed {
                return Err(lua_error("FoundList is destroyed"));
            }
            snapshots::to_lua(
                lua,
                serde_json::to_value(
                    state
                        .view
                        .as_ref()
                        .ok_or_else(|| lua_error("initialize FoundList first"))?
                        .stats(),
                )
                .map_err(lua_error)?,
            )
        });
        fields.add_field_method_get("Address", |_, s| Ok(FoundValues(s.clone(), false)));
        fields.add_field_method_get("Value", |_, s| Ok(FoundValues(s.clone(), true)));
        for name in [
            "initialize",
            "deinitialize",
            "destroy",
            "getCount",
            "getAddress",
            "getValue",
        ] {
            fields.add_field_method_get(name, move |lua, this| {
                let this = this.clone();
                lua.create_function(move |lua, values: MultiValue| {
                    if name == "getCount" {
                        return Ok(Value::Integer(this.count()? as i64));
                    }
                    if matches!(name, "getAddress" | "getValue") {
                        let v = args(values);
                        let n = int(&v, 0, -1)?;
                        if n < 0 {
                            return Err(lua_error("negative FoundList index"));
                        }
                        return Ok(Value::String(
                            lua.create_string(this.get(n as u64, name == "getValue")?)?,
                        ));
                    }
                    let mut s = this.0.lock().map_err(lua_error)?;
                    if s.destroyed {
                        return Err(lua_error("FoundList is destroyed"));
                    }
                    s.cache = None;
                    if name == "initialize" {
                        let view = {
                            let mut scan = s.scan.0.lock().map_err(lua_error)?;
                            if scan.worker.as_ref().is_some_and(|w| !w.is_finished()) {
                                return Err(lua_error(
                                    "waitTillDone before initializing FoundList",
                                ));
                            }
                            scan.finish()?;
                            scan.session
                                .as_ref()
                                .ok_or_else(|| lua_error("no successful scan"))?
                                .view()
                                .map_err(lua_error)?
                        };
                        s.view = Some(view);
                    } else {
                        s.view = None;
                        s.destroyed = name == "destroy";
                    }
                    Ok(Value::Nil)
                })
            });
        }
    }
    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        methods.add_meta_method(MetaMethod::Index, |_, s, index: u64| s.get(index, false));
    }
}
pub(crate) fn register(lua: &Lua, ctx: ScriptContext, registry: Registry) -> mlua::Result<()> {
    let globals = lua.globals();
    let aob_ctx = ctx.clone();
    globals.set(
        "createMemScan",
        lua.create_function(move |_, owner: Option<Value>| {
            if owner.is_some_and(|v| !matches!(v, Value::Nil)) {
                return Err(lua_error("GUI progress bars are unsupported"));
            }
            let state = Arc::new(Mutex::new(ScanState {
                context: ctx.clone(),
                session: None,
                worker: None,
                cancel: ctx.cancel.child(),
                progress: Arc::default(),
                destroyed: false,
                error: None,
            }));
            registry
                .lock()
                .map_err(lua_error)?
                .push(Arc::downgrade(&state));
            Ok(MemScan(state))
        })?,
    )?;
    globals.set(
        "createFoundList",
        lua.create_function(|_, scan: AnyUserData| {
            let scan = scan.borrow::<MemScan>()?.clone();
            scan.0.lock().map_err(lua_error)?.check()?;
            Ok(FoundList(Arc::new(Mutex::new(FoundState {
                scan,
                view: None,
                destroyed: false,
                cache: None,
            }))))
        })?,
    )?;
    for (name, value) in [
        ("soUnknownValue", 0),
        ("soExactValue", 1),
        ("soValueBetween", 2),
        ("soBiggerThan", 3),
        ("soSmallerThan", 4),
        ("soIncreasedValue", 5),
        ("soIncreasedValueBy", 6),
        ("soDecreasedValue", 7),
        ("soDecreasedValueBy", 8),
        ("soChanged", 9),
        ("soUnchanged", 10),
        ("rtRounded", 0),
        ("rtExtremerounded", 1),
        ("rtTruncated", 2),
        ("fsmNotAligned", 0),
        ("fsmAligned", 1),
        ("fsmLastDigits", 2),
    ] {
        globals.set(name, value)?;
    }
    let cer: mlua::Table = globals.get("cer")?;
    let scan = lua.create_table()?;
    scan.set(
        "aob",
        lua.create_function(move |lua, options: Value| {
            let mut json: serde_json::Value = table_api::decode(options)?;
            let pattern = json
                .get("pattern")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| lua_error("AOB options need pattern"))?
                .to_owned();
            json.as_object_mut().unwrap().remove("pattern");
            let options: ScanOptions = serde_json::from_value(json).map_err(lua_error)?;
            let mut session = ScanSession::new(aob_ctx.memory.clone(), ValueType::Bytes, options);
            session
                .first(ScanQuery::exact(pattern), &aob_ctx.cancel)
                .map_err(lua_error)?;
            let view = session.view().map_err(lua_error)?;
            let state = MemScan(Arc::new(Mutex::new(ScanState {
                context: aob_ctx.clone(),
                progress: session.progress.clone(),
                session: Some(session),
                worker: None,
                cancel: aob_ctx.cancel.child(),
                destroyed: false,
                error: None,
            })));
            lua.create_userdata(FoundList(Arc::new(Mutex::new(FoundState {
                scan: state,
                view: Some(view),
                destroyed: false,
                cache: None,
            }))))
        })?,
    )?;
    cer.set("scan", scan)?;
    Ok(())
}
