//! The Lua backend is selected at build time, before a session exists.
#[cfg(any(
    all(feature = "lua53", feature = "lua54"),
    not(any(feature = "lua53", feature = "lua54"))
))]
compile_error!("enable exactly one of lua53 or lua54");

#[cfg(feature = "lua53")]
pub const LUA_VERSION: &str = "5.3";
#[cfg(all(feature = "lua54", not(feature = "lua53")))]
pub const LUA_VERSION: &str = "5.4";
#[cfg(feature = "lua53")]
pub const LUA_RELEASE: &str = "5.3.6";
#[cfg(all(feature = "lua54", not(feature = "lua53")))]
pub const LUA_RELEASE: &str = "5.4.9";

pub fn runtime_info() -> serde_json::Value {
    serde_json::json!({
        "tool_version": env!("CARGO_PKG_VERSION"),
        "lua_version": LUA_VERSION,
        "lua_release": LUA_RELEASE,
        "host_pointer_width": std::mem::size_of::<usize>(),
    })
}
