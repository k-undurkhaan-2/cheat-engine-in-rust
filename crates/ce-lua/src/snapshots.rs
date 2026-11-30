use super::lua_error;
use ce_core::*;
use mlua::{Lua, Value};
use serde_json::{Map, Value as Json};

pub(crate) fn to_json(value: Value, depth: usize) -> mlua::Result<Json> {
    if depth > 32 {
        return Err(lua_error("snapshot configuration nesting exceeds 32"));
    }
    Ok(match value {
        Value::Nil => Json::Null,
        Value::Boolean(v) => Json::Bool(v),
        Value::Integer(v) => v.into(),
        Value::Number(v) => serde_json::Number::from_f64(v)
            .map(Json::Number)
            .ok_or_else(|| lua_error("nonfinite configuration number"))?,
        Value::String(v) => v.to_str()?.to_string().into(),
        Value::Table(t) => {
            if t.raw_len() > 0 {
                let length = t.raw_len();
                let mut values = vec![Json::Null; length];
                let mut count = 0;
                for pair in t.pairs::<Value, Value>() {
                    let (k, v) = pair?;
                    let Value::Integer(k) = k else {
                        return Err(lua_error("mixed snapshot array and object"));
                    };
                    if k < 1 || k as usize > length {
                        return Err(lua_error("snapshot arrays must be contiguous"));
                    }
                    values[k as usize - 1] = to_json(v, depth + 1)?;
                    count += 1;
                }
                if count != length {
                    return Err(lua_error("snapshot arrays must be contiguous"));
                }
                Json::Array(values)
            } else {
                let mut map = Map::new();
                for pair in t.pairs::<String, Value>() {
                    let (k, v) = pair?;
                    let mut value = to_json(v, depth + 1)?;
                    if k == "ids" && value.as_object().is_some_and(|v| v.is_empty()) {
                        value = Json::Array(Vec::new());
                    }
                    map.insert(k, value);
                }
                Json::Object(map)
            }
        }
        _ => return Err(lua_error("snapshot options must contain only data")),
    })
}
pub(crate) fn to_lua(lua: &Lua, value: Json) -> mlua::Result<Value> {
    Ok(match value {
        Json::Null => Value::Nil,
        Json::Bool(v) => Value::Boolean(v),
        Json::String(v) => Value::String(lua.create_string(v)?),
        Json::Number(n) => {
            if let Some(n) = n.as_i64() {
                Value::Integer(n)
            } else {
                Value::Number(n.as_f64().ok_or_else(|| lua_error("number out of range"))?)
            }
        }
        Json::Array(values) => {
            let t = lua.create_table()?;
            for (i, v) in values.into_iter().enumerate() {
                t.set(i + 1, to_lua(lua, v)?)?;
            }
            Value::Table(t)
        }
        Json::Object(values) => {
            let t = lua.create_table()?;
            for (k, v) in values {
                t.set(k, to_lua(lua, v)?)?;
            }
            Value::Table(t)
        }
    })
}
pub(crate) fn register(lua: &Lua, ctx: ScriptContext) -> mlua::Result<()> {
    let cer = lua.create_table()?;
    let snapshot = lua.create_table()?;
    snapshot.set(
        "capture",
        lua.create_function(move |lua, options: Value| {
            let request: SnapshotRequest = if let Value::String(s) = options {
                serde_json::from_str(s.to_str()?.as_ref()).map_err(lua_error)?
            } else {
                serde_json::from_value(to_json(options, 0)?).map_err(lua_error)?
            };
            let report = capture_snapshot(&ctx, &request, None, &SnapshotProgress::default())
                .map_err(lua_error)?;
            to_lua(lua, serde_json::to_value(report).map_err(lua_error)?)
        })?,
    )?;
    cer.set("snapshot", snapshot)?;
    lua.globals().set("cer", cer)
}
