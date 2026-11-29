use super::*;
use mlua::{MetaMethod, UserData, UserDataFields, UserDataMethods};

#[derive(Clone)]
pub(crate) struct Record {
    pub id: u32,
    pub context: ScriptContext,
}
impl Record {
    fn record(&self) -> mlua::Result<MemoryRecord> {
        self.context
            .table
            .lock()
            .map_err(lua_error)?
            .record(self.id)
            .map_err(lua_error)
    }
    fn set(&self, key: &str, value: &str) -> mlua::Result<()> {
        self.context.freezes.remove(self.id);
        self.context
            .table
            .lock()
            .map_err(lua_error)?
            .set(self.id, key, value)
            .map_err(lua_error)
    }
    fn value(&self) -> mlua::Result<String> {
        let record = self.record()?;
        record.ensure_supported().map_err(lua_error)?;
        let ty = record
            .value_type
            .ok_or_else(|| lua_error("unsupported record value type"))?;
        let length = ty.width().unwrap_or(record.length);
        if length > 16 * 1024 * 1024 {
            return Err(lua_error("record length exceeds 16 MiB"));
        }
        let mut bytes = vec![0; length];
        let resolved = record
            .address
            .resolve(&*self.context.memory, &self.context.symbols)
            .map_err(lua_error)?;
        read_exact(&*self.context.memory, resolved, &mut bytes).map_err(lua_error)?;
        Ok(ty.format(&bytes))
    }
    fn write(&self, value: Value) -> mlua::Result<()> {
        self.context
            .write_record(self.id, &value_text(value)?, false)
            .map_err(lua_error)?;
        Ok(())
    }
}
impl UserData for Record {
    fn add_fields<F: UserDataFields<Self>>(fields: &mut F) {
        fields.add_field_method_get("ID", |_, r| Ok(r.id));
        fields.add_field_method_get("Description", |_, r| Ok(r.record()?.description));
        fields.add_field_method_set("Description", |_, r, v: String| r.set("description", &v));
        fields.add_field_method_get("Address", |_, r| Ok(r.record()?.address.base));
        fields.add_field_method_set("Address", |_, r, v: Value| {
            r.set(
                "address",
                &match v {
                    Value::Integer(i) => format!("{i:X}"),
                    v => value_text(v)?,
                },
            )
        });
        fields.add_field_method_get("CurrentAddress", |_, r| {
            r.record()?
                .address
                .resolve(&*r.context.memory, &r.context.symbols)
                .map_err(lua_error)
        });
        fields.add_field_method_get("Value", |_, r| r.value());
        fields.add_field_method_set("Value", |_, r, v: Value| r.write(v));
        fields.add_field_method_get("NumericalValue", |_, r| Ok(r.value()?.parse::<f64>().ok()));
        fields.add_field_method_get("Active", |_, r| {
            Ok(r.context.freezes.active(r.id)
                || r.context
                    .active_scripts
                    .lock()
                    .map_err(lua_error)?
                    .contains(&r.id))
        });
        fields.add_field_method_set("Active", |lua, r, v: bool| {
            let record = r.record()?;
            record.ensure_supported().map_err(lua_error)?;
            let active = r.context.freezes.active(r.id)
                || r.context
                    .active_scripts
                    .lock()
                    .map_err(lua_error)?
                    .contains(&r.id);
            if active == v {
                return Ok(());
            }
            if let Some(source) = record.script {
                let sections = lua_sections(&source).map_err(lua_error)?;
                lua.globals().set("syntaxcheck", false)?;
                let returned = lua
                    .load(if v { &sections.0 } else { &sections.1 })
                    .set_name(format!("CT entry {}", r.id))
                    .eval::<Value>()?;
                if let Value::String(text) = returned
                    && !text.as_bytes().is_empty()
                {
                    return Err(lua_error(
                        "returning assembler text from CT Lua is unsupported",
                    ));
                }
                let mut active = r.context.active_scripts.lock().map_err(lua_error)?;
                if v {
                    active.insert(r.id);
                } else {
                    active.remove(&r.id);
                }
                Ok(())
            } else {
                r.context.set_active(r.id, v).map_err(lua_error)
            }
        });
        fields.add_field_method_get("IsGroupHeader", |_, r| Ok(r.record()?.group));
        fields.add_field_method_set("IsGroupHeader", |_, r, v: bool| {
            r.set("group", if v { "true" } else { "false" })
        });
        fields.add_field_method_get("OffsetCount", |_, r| Ok(r.record()?.address.offsets.len()));
        fields.add_field_method_set("OffsetCount", |_, r, count: usize| {
            if count > 64 {
                return Err(lua_error("at most 64 pointer offsets"));
            }
            let mut offsets = r.record()?.address.offsets;
            offsets.resize(count, 0);
            r.set("offsets", &format_offsets(&offsets))
        });
        fields.add_field_method_get("Offset", |_, r| Ok(Offsets(r.clone())));
        fields.add_field_method_get("Type", |_, r| Ok(type_code(r.record()?.value_type)));
        fields.add_field_method_set("Type", |_, r, code: u32| r.set("type", type_name(code)?));
        fields.add_field_method_get("destroy", |lua, r| {
            let r = r.clone();
            lua.create_function(move |_, ()| r.context.remove_record(r.id).map_err(lua_error))
        });
    }
}
fn type_code(ty: Option<ValueType>) -> u32 {
    match ty {
        Some(ValueType::U8 | ValueType::I8) => 0,
        Some(ValueType::U16 | ValueType::I16) => 1,
        Some(ValueType::U32 | ValueType::I32) => 2,
        Some(ValueType::U64 | ValueType::I64) => 3,
        Some(ValueType::F32) => 4,
        Some(ValueType::F64) => 5,
        Some(ValueType::Utf8 | ValueType::Utf16) => 6,
        Some(ValueType::Bytes) => 8,
        _ => 11,
    }
}
fn type_name(code: u32) -> mlua::Result<&'static str> {
    match code {
        0 => Ok("u8"),
        1 => Ok("u16"),
        2 => Ok("u32"),
        3 => Ok("u64"),
        4 => Ok("f32"),
        5 => Ok("f64"),
        6 => Ok("utf8"),
        8 => Ok("bytes"),
        _ => Err(lua_error("unsupported CE variable type")),
    }
}
fn format_offsets(offsets: &[i64]) -> String {
    offsets
        .iter()
        .map(|v| {
            if *v < 0 {
                format!("-{:X}", v.unsigned_abs())
            } else {
                format!("{v:X}")
            }
        })
        .collect::<Vec<_>>()
        .join(",")
}
struct Offsets(Record);
impl UserData for Offsets {
    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        methods.add_meta_method(MetaMethod::Index, |_, r, index: usize| {
            r.0.record()?
                .address
                .offsets
                .get(index)
                .copied()
                .ok_or_else(|| lua_error("offset index out of range"))
        });
        methods.add_meta_method(
            MetaMethod::NewIndex,
            |_, r, (index, value): (usize, i64)| {
                let mut offsets = r.0.record()?.address.offsets;
                if index >= offsets.len() {
                    return Err(lua_error("offset index out of range"));
                }
                offsets[index] = value;
                r.0.set("offsets", &format_offsets(&offsets))
            },
        );
    }
}
#[derive(Clone)]
pub(crate) struct AddressList(pub ScriptContext);
impl UserData for AddressList {
    fn add_fields<F: UserDataFields<Self>>(fields: &mut F) {
        fields.add_field_method_get("Count", |_, list| {
            Ok(list
                .0
                .table
                .lock()
                .map_err(lua_error)?
                .records()
                .map_err(lua_error)?
                .len())
        });
        fields.add_field_method_get("getMemoryRecordByID", |lua, list| {
            let context = list.0.clone();
            lua.create_function(move |_, id: u32| {
                Ok(context
                    .table
                    .lock()
                    .map_err(lua_error)?
                    .record(id)
                    .ok()
                    .map(|_| Record {
                        id,
                        context: context.clone(),
                    }))
            })
        });
        fields.add_field_method_get("getMemoryRecordByDescription", |lua, list| {
            let context = list.0.clone();
            lua.create_function(move |_, description: String| {
                Ok(context
                    .table
                    .lock()
                    .map_err(lua_error)?
                    .records()
                    .map_err(lua_error)?
                    .iter()
                    .find(|r| r.description == description)
                    .map(|r| Record {
                        id: r.id,
                        context: context.clone(),
                    }))
            })
        });
        fields.add_field_method_get("getMemoryRecord", |lua, list| {
            let context = list.0.clone();
            lua.create_function(move |_, index: usize| {
                Ok(context
                    .table
                    .lock()
                    .map_err(lua_error)?
                    .records()
                    .map_err(lua_error)?
                    .get(index)
                    .map(|r| Record {
                        id: r.id,
                        context: context.clone(),
                    }))
            })
        });
        fields.add_field_method_get("createMemoryRecord", |lua, list| {
            let context = list.0.clone();
            lua.create_function(move |_, ()| {
                let id = context
                    .table
                    .lock()
                    .map_err(lua_error)?
                    .add("New record", ValueType::U32, "0", None)
                    .map_err(lua_error)?;
                Ok(Record {
                    id,
                    context: context.clone(),
                })
            })
        });
    }
    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        methods.add_meta_method(MetaMethod::Index, |_, list, index: usize| {
            Ok(list
                .0
                .table
                .lock()
                .map_err(lua_error)?
                .records()
                .map_err(lua_error)?
                .get(index)
                .map(|r| Record {
                    id: r.id,
                    context: list.0.clone(),
                }))
        });
    }
}
#[derive(Clone)]
pub(crate) struct StringList(pub Arc<Mutex<Option<Vec<String>>>>);
impl UserData for StringList {
    fn add_fields<F: UserDataFields<Self>>(fields: &mut F) {
        fields.add_field_method_get("Count", |_, list| {
            Ok(list
                .0
                .lock()
                .map_err(lua_error)?
                .as_ref()
                .ok_or_else(|| lua_error("destroyed StringList"))?
                .len())
        });
        fields.add_field_method_get("destroy", |lua, list| {
            let list = list.clone();
            lua.create_function(move |_, ()| {
                *list.0.lock().map_err(lua_error)? = None;
                Ok(())
            })
        });
    }
    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        methods.add_meta_method(MetaMethod::Index, |_, list, index: usize| {
            Ok(list
                .0
                .lock()
                .map_err(lua_error)?
                .as_ref()
                .ok_or_else(|| lua_error("destroyed StringList"))?
                .get(index)
                .cloned())
        });
    }
}
pub(crate) struct TimerState {
    pub interval: Duration,
    pub next: Instant,
    pub enabled: bool,
    pub callback: Option<Function>,
    pub destroyed: bool,
    pub once: bool,
}
#[derive(Clone)]
pub(crate) struct Timer(pub Arc<Mutex<TimerState>>);
impl UserData for Timer {
    fn add_fields<F: UserDataFields<Self>>(fields: &mut F) {
        fields.add_field_method_get("Interval", |_, t| {
            Ok(t.0.lock().map_err(lua_error)?.interval.as_millis() as u64)
        });
        fields.add_field_method_set("Interval", |_, t, millis: u64| {
            if millis == 0 {
                return Err(lua_error("timer interval must be positive"));
            }
            let mut state = t.0.lock().map_err(lua_error)?;
            state.interval = Duration::from_millis(millis);
            state.next = Instant::now() + state.interval;
            Ok(())
        });
        fields.add_field_method_get("Enabled", |_, t| Ok(t.0.lock().map_err(lua_error)?.enabled));
        fields.add_field_method_set("Enabled", |_, t, v: bool| {
            let mut state = t.0.lock().map_err(lua_error)?;
            state.enabled = v;
            state.next = Instant::now() + state.interval;
            Ok(())
        });
        fields.add_field_method_get("OnTimer", |_, t| {
            Ok(t.0.lock().map_err(lua_error)?.callback.clone())
        });
        fields.add_field_method_set("OnTimer", |_, t, v: Option<Function>| {
            t.0.lock().map_err(lua_error)?.callback = v;
            Ok(())
        });
        fields.add_field_method_get("destroy", |lua, t| {
            let timer = t.clone();
            lua.create_function(move |_, ()| {
                let mut state = timer.0.lock().map_err(lua_error)?;
                state.destroyed = true;
                state.callback = None;
                Ok(())
            })
        });
    }
}
