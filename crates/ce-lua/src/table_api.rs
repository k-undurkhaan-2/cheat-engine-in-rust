use super::*;
use mlua::Table;
use serde::de::DeserializeOwned;

pub(crate) fn decode<T: DeserializeOwned>(value: Value) -> mlua::Result<T> {
    if let Value::String(text) = value {
        serde_json::from_str(text.to_str()?.as_ref()).map_err(lua_error)
    } else {
        serde_json::from_value(snapshots::to_json(value, 0)?).map_err(lua_error)
    }
}
fn batch_request(value: Value) -> mlua::Result<TableBatchRequest> {
    let Value::Table(table) = value else {
        return decode(value);
    };
    let mut object = serde_json::Map::new();
    for pair in table.pairs::<String, Value>() {
        let (key, value) = pair?;
        let value = if key == "values" {
            let Value::Table(values) = value else {
                return Err(lua_error("batch values must be an ID-to-string table"));
            };
            let mut map = serde_json::Map::new();
            for entry in values.pairs::<Value, Value>() {
                let (id, value) = entry?;
                let id = value_text(id)?
                    .parse::<u32>()
                    .map_err(lua_error)?
                    .to_string();
                if map.insert(id, value_text(value)?.into()).is_some() {
                    return Err(lua_error("duplicate batch value ID"));
                }
            }
            serde_json::Value::Object(map)
        } else {
            let mut json = snapshots::to_json(value, 0)?;
            if key == "ids" && json.as_object().is_some_and(|o| o.is_empty()) {
                json = serde_json::json!([]);
            }
            json
        };
        object.insert(key, value);
    }
    serde_json::from_value(object.into()).map_err(lua_error)
}
pub(crate) fn activate(
    lua: &Lua,
    context: &ScriptContext,
    id: u32,
    active: bool,
) -> mlua::Result<()> {
    // Uses the existing MemoryRecord setter, including its active-state checks.
    lua.load("local record, active = ...; record.Active = active")
        .set_name("CT activation")
        .call::<()>((
            Record {
                id,
                context: context.clone(),
            },
            active,
        ))
}
pub(crate) fn batch(
    lua: &Lua,
    context: &ScriptContext,
    request: &TableBatchRequest,
) -> Result<TableBatchReport> {
    execute_table_batch(context, request, |id, active| {
        activate(lua, context, id, active).map_err(|e| Error::Script(e.to_string()))
    })
}
pub(crate) fn register(lua: &Lua, context: ScriptContext) -> mlua::Result<()> {
    let cer: Table = lua.globals().get("cer")?;
    let table = lua.create_table()?;
    let ctx = context.clone();
    table.set(
        "list",
        lua.create_function(
            move |lua, (ids, recursive): (Option<Vec<u32>>, Option<bool>)| {
                let table = ctx.table.lock().map_err(lua_error)?;
                let records = table
                    .selected_ids(&ids.unwrap_or_default(), recursive.unwrap_or(false))
                    .map_err(lua_error)?
                    .into_iter()
                    .map(|id| table.record(id))
                    .collect::<Result<Vec<_>>>()
                    .map_err(lua_error)?;
                snapshots::to_lua(lua, serde_json::to_value(records).map_err(lua_error)?)
            },
        )?,
    )?;
    let ctx = context.clone();
    table.set(
        "move",
        lua.create_function(
            move |_, (id, parent, position): (u32, Option<u32>, Option<usize>)| {
                ctx.table
                    .lock()
                    .map_err(lua_error)?
                    .move_record(id, parent, position)
                    .map_err(lua_error)
            },
        )?,
    )?;
    let ctx = context.clone();
    table.set(
        "set",
        lua.create_function(move |lua, (id, field, value): (u32, String, Value)| {
            let value = value_text(value)?;
            ctx.table
                .lock()
                .map_err(lua_error)?
                .clone()
                .set(id, &field, &value)
                .map_err(lua_error)?;
            aa::before_edit(lua, &ctx, id, false).map_err(lua_error)?;
            ctx.set_record_field(id, &field, &value).map_err(lua_error)
        })?,
    )?;
    let ctx = context.clone();
    table.set(
        "add",
        lua.create_function(
            move |_, (description, ty, address, parent): (String, String, String, Option<u32>)| {
                ctx.table
                    .lock()
                    .map_err(lua_error)?
                    .add(
                        &description,
                        ty.parse().map_err(lua_error)?,
                        &address,
                        parent,
                    )
                    .map_err(lua_error)
            },
        )?,
    )?;
    let ctx = context.clone();
    table.set(
        "remove",
        lua.create_function(move |lua, id: u32| {
            aa::before_edit(lua, &ctx, id, true).map_err(lua_error)?;
            ctx.remove_record(id).map_err(lua_error)
        })?,
    )?;
    let ctx = context.clone();
    table.set(
        "export",
        lua.create_function(move |_, path: String| {
            ctx.table
                .lock()
                .map_err(lua_error)?
                .save(path)
                .map_err(lua_error)
        })?,
    )?;
    table.set(
        "batch",
        lua.create_function(move |lua, options: Value| {
            let report = batch(lua, &context, &batch_request(options)?).map_err(lua_error)?;
            snapshots::to_lua(lua, serde_json::to_value(report).map_err(lua_error)?)
        })?,
    )?;
    cer.set("table", table)
}
