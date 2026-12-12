//! Only the owned fixture executes generated code, on GitHub-hosted Windows.
#![cfg(all(windows, target_arch = "x86_64"))]
use ce_core::*;
use ce_lua::{LuaRuntime, SourceOrigin};
use serde_json::Value;
use std::{
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::Arc,
};

struct Fixture {
    child: Child,
    output: BufReader<std::process::ChildStdout>,
    code: u64,
}
impl Fixture {
    fn new(x86: bool) -> Self {
        assert_eq!(std::env::var("GITHUB_ACTIONS").as_deref(), Ok("true"));
        assert_eq!(
            std::env::var("RUNNER_ENVIRONMENT").as_deref(),
            Ok("github-hosted")
        );
        let executable = if x86 {
            Path::new(env!("CARGO_BIN_EXE_cer-test-target"))
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .join("i686-pc-windows-msvc/debug/cer-test-target.exe")
        } else {
            PathBuf::from(env!("CARGO_BIN_EXE_cer-test-target"))
        };
        let mut child = Command::new(executable)
            .arg("--aa-fixture")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        let info: Value = serde_json::from_str(&line).unwrap();
        Self {
            child,
            output,
            code: info["code"].as_u64().unwrap(),
        }
    }
    fn execute(&mut self) -> u64 {
        writeln!(self.child.stdin.as_mut().unwrap(), "execute").unwrap();
        let mut line = String::new();
        self.output.read_line(&mut line).unwrap();
        serde_json::from_str::<Value>(&line).unwrap()["return"]
            .as_u64()
            .unwrap()
    }
    fn context(&self) -> ScriptContext {
        ScriptContext::new(Arc::new(ProcessSession::open(self.child.id()).unwrap()))
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
fn quote(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\\', "/"))
}

#[test]
#[ignore = "hosted native runtime acceptance"]
fn relocated_instructions_execute_and_shared_code_survives_disable_x86_x64() {
    for x86 in [false, true] {
        let mut fixture = Fixture::new(x86);
        let context = fixture.context();
        let mut runtime = LuaRuntime::new(context.clone()).unwrap();
        let mut previous = None;
        for (offset, expected) in [(0, 42), (0x20, 46), (0x60, 11), (0x80, 11), (0xa0, 48)] {
            let source = format!(
                "globalalloc(shared_code,512,{0:X})\n[ENABLE]\nlabel(body)\nshared_code:\ndb 90\nalign(10,CC)\nbody:\nxor eax,eax\nreassemble({1:X})\nadd eax,#35\nret\n{0:X}:\njmp body\n[DISABLE]\n",
                fixture.code,
                fixture.code + offset
            );
            runtime.aa_check(&source).unwrap();
            assert_eq!(fixture.execute(), 7);
            let handle = runtime.aa_enable(&source).unwrap();
            let global = runtime.aa_globals().unwrap()[0].allocation.clone();
            if let Some(address) = previous {
                assert_eq!(address, global.address);
            }
            previous = Some(global.address);
            assert_eq!(fixture.execute(), expected, "x86={x86}, offset={offset:X}");
            let mut padding = [0; 15];
            read_exact(&*context.memory, global.address + 1, &mut padding).unwrap();
            assert_eq!(padding, [0xcc; 15]);
            runtime.aa_disable(handle.id).unwrap();
            assert_eq!(fixture.execute(), 7);
            assert!(runtime.aa_globals().unwrap()[0].registered);
        }
        let address = previous.unwrap();
        runtime.aa_clear_globals().unwrap();
        assert!(context.memory.read_into(address, &mut [0; 1]).is_err());
    }
}

#[test]
#[ignore = "hosted native runtime acceptance"]
fn lua_and_ct_share_globals_and_saved_nested_dependencies_x86_x64() {
    for x86 in [false, true] {
        let fixture = Fixture::new(x86);
        let context = fixture.context();
        let mut runtime = LuaRuntime::new(context.clone()).unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("nested parts")).unwrap();
        std::fs::write(dir.path().join("nested parts/outer.cea"), "include(inner)").unwrap();
        let inner = dir.path().join("nested parts/inner.cea");
        std::fs::write(&inner, "shared:\ndq 99\nunregistersymbol(shared)").unwrap();
        let script = "globalalloc(shared,8)\n[ENABLE]\nshared:\ndq 42\n[DISABLE]\ninclude(\"nested parts/outer\")";
        let table_path = dir.path().join("example.ct");
        let mut table = CheatTable::default();
        let id = table.add("Shared", ValueType::U8, "0", None).unwrap();
        table.set(id, "script", script).unwrap();
        table.save(&table_path).unwrap();
        *context.table.lock().unwrap() = CheatTable::load(&table_path).unwrap();
        runtime
            .aa_check_with_origin(script, SourceOrigin::table(&table_path, id))
            .unwrap();
        assert!(runtime.aa_globals().unwrap().is_empty());
        runtime.execute(&format!("record=getAddressList().getMemoryRecordByID({id}); record.Active=true; address=getAddress('shared'); assert(readQword(address)==0x42); local ok; ok,handle=autoAssemble('globalalloc(SHARED,8)'); assert(ok); assert(getAddress('shared')==address); assert(autoAssemble('',false,handle))"), "shared Lua and CT").unwrap();
        std::fs::remove_file(inner).unwrap();
        runtime
            .execute(
                "record.Active=false; assert(readQword(address)==0x99)",
                "snapshot disable",
            )
            .unwrap();
        assert!(!runtime.aa_globals().unwrap()[0].registered);
        runtime.cleanup().unwrap();
        assert!(runtime.aa_globals().unwrap().is_empty());
    }
}

#[test]
#[ignore = "hosted native runtime acceptance"]
fn cli_file_origin_globals_clear_and_command_eof_cleanup() {
    for x86 in [false, true] {
        let mut fixture = Fixture::new(x86);
        let dir = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("body.cea"), format!("globalalloc(shared_code,128,{0:X})\nshared_code:\nreassemble({0:X})\nadd eax,#35\nret\n{0:X}:\njmp shared_code", fixture.code)).unwrap();
        let source = dir.path().join("file with spaces.cea");
        std::fs::write(&source, "[ENABLE]\ninclude(body)\n[DISABLE]").unwrap();
        let commands = dir.path().join("commands.txt");
        std::fs::write(
            &commands,
            format!(
                "aa check {}\naa globals\naa globals clear\naa enable {}\naa globals\n",
                quote(&source),
                quote(&source)
            ),
        )
        .unwrap();
        let result = Command::new(env!("CARGO_BIN_EXE_cer"))
            .args([
                "--pid",
                &fixture.child.id().to_string(),
                "--json",
                "--commands",
            ])
            .arg(commands)
            .current_dir(cwd.path())
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{} {}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        let rows: Vec<Value> = String::from_utf8(result.stdout)
            .unwrap()
            .lines()
            .map(|s| serde_json::from_str(s).unwrap())
            .collect();
        assert_eq!(rows[1], serde_json::json!([]));
        assert_eq!(rows[2], serde_json::json!([]));
        let address = rows[4][0]["address"].as_u64().unwrap();
        assert!(rows[4][0]["registered"].as_bool().unwrap());
        assert_eq!(fixture.execute(), 7);
        assert!(
            fixture
                .context()
                .memory
                .read_into(address, &mut [0; 1])
                .is_err()
        );
    }
}

#[test]
#[ignore = "hosted native runtime acceptance"]
fn table_and_target_replacement_release_shared_pool() {
    let fixture = Fixture::new(false);
    let replacement = Fixture::new(false);
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("shared.cea");
    std::fs::write(&script, "globalalloc(shared,8)\nshared:\ndq 42").unwrap();
    let empty = dir.path().join("empty.ct");
    CheatTable::default().save(&empty).unwrap();
    let commands = dir.path().join("commands.txt");
    std::fs::write(&commands, format!("aa enable {}\naa globals\ntable load {}\naa globals\naa enable {}\naa globals\nattach {}\naa globals\n", quote(&script), quote(&empty), quote(&script), replacement.child.id())).unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_cer"))
        .args([
            "--pid",
            &fixture.child.id().to_string(),
            "--json",
            "--commands",
        ])
        .arg(commands)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let rows: Vec<Value> = String::from_utf8(result.stdout)
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(rows[3], serde_json::json!([]));
    assert_eq!(rows[7], serde_json::json!([]));
    for index in [1, 5] {
        let address = rows[index][0]["address"].as_u64().unwrap();
        assert!(
            fixture
                .context()
                .memory
                .read_into(address, &mut [0; 1])
                .is_err()
        );
    }
}

#[test]
#[ignore = "hosted native runtime acceptance"]
fn target_exit_discards_shared_and_private_resources() {
    let mut fixture = Fixture::new(false);
    let mut runtime = LuaRuntime::new(fixture.context()).unwrap();
    runtime
        .aa_enable("globalalloc(shared,8)\nalloc(private,8)")
        .unwrap();
    fixture.child.kill().unwrap();
    fixture.child.wait().unwrap();
    runtime.cleanup().unwrap();
    assert!(runtime.aa_list().unwrap().is_empty());
    assert!(runtime.aa_globals().unwrap().is_empty());
}

#[path = "phase7/v071.rs"]
mod v071;
