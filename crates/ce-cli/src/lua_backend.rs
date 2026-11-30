use ce_core::{Result, invalid};
use std::process::{Command, Stdio};

/// Returns a child exit code when this process only dispatches to its companion.
pub fn dispatch(version: Option<&str>, child: Option<&str>) -> Result<Option<i32>> {
    if let Some(expected) = child {
        let actual = format!("{}:{}", env!("CARGO_PKG_VERSION"), ce_lua::LUA_VERSION);
        if expected != actual || version != Some(ce_lua::LUA_VERSION) {
            return Err(invalid("Lua companion backend or package version mismatch"));
        }
        return Ok(None);
    }
    let requested = version.unwrap_or(ce_lua::LUA_VERSION);
    if requested == ce_lua::LUA_VERSION {
        return Ok(None);
    }
    let executable = std::env::current_exe()?.with_file_name(match requested {
        "5.3" => "cer.exe",
        "5.4" => "cer-lua54.exe",
        _ => return Err(invalid("Lua version must be 5.3 or 5.4")),
    });
    if !executable.is_file() {
        return Err(invalid(format!(
            "Lua {requested} companion missing: {}",
            executable.display()
        )));
    }
    // Both processes share the console. Only the session process handles the
    // cancellation; keep this dispatcher alive until it can forward its status.
    ctrlc::set_handler(|| {}).map_err(|e| invalid(e.to_string()))?;
    let status = Command::new(executable)
        .args(std::env::args_os().skip(1))
        .arg("--lua-dispatched")
        .arg(format!("{}:{requested}", env!("CARGO_PKG_VERSION")))
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()?;
    Ok(Some(status.code().unwrap_or(1)))
}
