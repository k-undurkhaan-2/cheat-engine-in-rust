use super::*;
use mlua::Table;
pub(crate) fn register(lua: &Lua, context: ScriptContext) -> mlua::Result<()> {
    let cer: Table = lua.globals().get("cer")?;
    let pointer = lua.create_table()?;
    for operation in [
        "map",
        "scan",
        "rescan",
        "info",
        "verify",
        "results",
        "export",
        "add-to-table",
    ] {
        let ctx = context.clone();
        pointer.set(
            operation.replace('-', "_"),
            lua.create_function(move |lua, options: Value| {
                let mut options: serde_json::Value = table_api::decode(options)?;
                options
                    .as_object_mut()
                    .ok_or_else(|| lua_error("pointer options must be an object"))?
                    .insert("operation".into(), operation.into());
                let command: PointerCommand = serde_json::from_value(options).map_err(lua_error)?;
                let result = execute_pointer_command(
                    Some(&ctx),
                    command,
                    &ctx.cancel,
                    &PointerProgress::default(),
                )
                .map_err(lua_error)?;
                snapshots::to_lua(lua, result)
            })?,
        )?;
    }
    cer.set("pointer", pointer)
}
