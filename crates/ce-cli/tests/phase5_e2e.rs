//! Real native code is opt-in and runs only in GitHub-hosted Windows acceptance.
#![cfg(all(windows, target_arch = "x86_64"))]
use ce_core::*;
use ce_lua::LuaRuntime;
use ce_native::*;
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};
const TIMEOUT: Duration = Duration::from_secs(15);
fn hosted() {
    assert_eq!(
        std::env::var("GITHUB_ACTIONS").as_deref(),
        Ok("true"),
        "runtime acceptance belongs on GitHub-hosted Windows"
    );
}
fn host() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_cer-script-host"))
}
fn dll(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/phase4/dlls")
        .join(format!("{name}.dll"))
}
fn spec(ty: &str, args: Value) -> CallSpec {
    serde_json::from_value(json!({"version":1,"return_type":ty,"args":args})).unwrap()
}
fn export(entry: &str, ty: &str, args: Value) -> DllInvocation {
    DllInvocation::Export {
        entry: entry.into(),
        spec: spec(ty, args),
    }
}
fn value(result: DllResult) -> String {
    let DllResult::Export(result) = result else {
        panic!("wrong result")
    };
    result.return_value.value.unwrap()
}
struct Fixture {
    child: Child,
    output: BufReader<std::process::ChildStdout>,
    info: Value,
}
impl Fixture {
    fn new(x86: bool) -> Self {
        hosted();
        let exe = if x86 {
            host()
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .join("i686-pc-windows-msvc/debug/cer-test-target.exe")
        } else {
            PathBuf::from(env!("CARGO_BIN_EXE_cer-test-target"))
        };
        let mut child = Command::new(exe)
            .arg("--aa-fixture")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        let info = serde_json::from_str(&line).unwrap();
        Self {
            child,
            output,
            info,
        }
    }
    fn send(&mut self, text: &str) -> Value {
        writeln!(self.child.stdin.as_mut().unwrap(), "{text}").unwrap();
        let mut line = String::new();
        self.output.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }
    fn context(&self) -> ScriptContext {
        let ctx = ScriptContext::new(Arc::new(ProcessSession::open(self.child.id()).unwrap()));
        ctx.symbols
            .write()
            .unwrap()
            .insert("fixture_value".into(), self.info["value"].as_u64().unwrap());
        ctx
    }
    fn modules(&self) -> Vec<String> {
        ProcessSession::open(self.child.id())
            .unwrap()
            .modules()
            .unwrap()
            .into_iter()
            .map(|m| m.name.to_ascii_lowercase())
            .collect()
    }
    fn wait_unloaded(&self) {
        let start = Instant::now();
        while self.modules().iter().any(|n| n == "cer_injected_host.dll") {
            assert!(start.elapsed() < TIMEOUT, "target host remained loaded");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
#[ignore = "hosted native runtime acceptance"]
fn persistent_modules_preserve_globals_and_release_in_all_modes() {
    let mut fixture = Fixture::new(false);
    for mode in [DllMode::Isolated, DllMode::Inproc, DllMode::Injected] {
        let registry = DllRegistry::default();
        let context = NativeContext::from_script(fixture.context());
        let module = registry
            .load(host(), &dll("ordinary"), mode, context.clone(), TIMEOUT)
            .unwrap();
        for expected in ["1", "2"] {
            assert_eq!(
                value(
                    registry
                        .invoke(
                            module.id,
                            export("counter", "i32", json!([])),
                            context.clone(),
                            TIMEOUT
                        )
                        .unwrap()
                ),
                expected
            );
        }
        if mode == DllMode::Isolated {
            registry
                .invoke(
                    module.id,
                    export("streams", "void", json!([])),
                    context.clone(),
                    TIMEOUT,
                )
                .unwrap();
            let logs = context.logs.lock().unwrap().join("\n");
            assert!(logs.contains("ordinary stdout") && logs.contains("ordinary stderr"));
        }
        let pid = value(
            registry
                .invoke(
                    module.id,
                    export("execution_pid", "u32", json!([])),
                    context.clone(),
                    TIMEOUT,
                )
                .unwrap(),
        )
        .parse::<u32>()
        .unwrap();
        match mode {
            DllMode::Injected => assert_eq!(pid, fixture.child.id()),
            DllMode::Inproc => assert_eq!(pid, std::process::id()),
            DllMode::Isolated => {
                assert_ne!(pid, fixture.child.id());
                assert_ne!(pid, std::process::id());
            }
        }
        registry.unload(module.id, TIMEOUT).unwrap();
        assert!(registry.list().unwrap().is_empty());
        if mode == DllMode::Injected {
            fixture.wait_unloaded();
            assert!(!fixture.modules().iter().any(|m| m == "ordinary.dll"));
        }
        let next = registry
            .load(host(), &dll("ordinary"), mode, context.clone(), TIMEOUT)
            .unwrap();
        assert_ne!(next.id, module.id);
        assert_eq!(
            value(
                registry
                    .invoke(
                        next.id,
                        export("counter", "i32", json!([])),
                        context,
                        TIMEOUT
                    )
                    .unwrap()
            ),
            "1"
        );
        registry.shutdown().unwrap();
    }
    assert_eq!(fixture.send("get")["value"], 123456);
}

#[test]
#[ignore = "hosted native runtime acceptance"]
fn busy_unload_is_rejected_and_isolated_crash_and_timeout_are_reaped() {
    hosted();
    let registry = DllRegistry::default();
    let ctx = NativeContext::default();
    let module = registry
        .load(
            host(),
            &dll("ordinary"),
            DllMode::Isolated,
            ctx.clone(),
            TIMEOUT,
        )
        .unwrap();
    let captured = registry.clone();
    let id = module.id;
    let task = std::thread::spawn(move || {
        captured.invoke(
            id,
            export("sleep_ms", "i32", json!([{"type":"u32","value":"500"}])),
            NativeContext::default(),
            TIMEOUT,
        )
    });
    let began = Instant::now();
    while registry.list().unwrap()[0].state != "running" {
        assert!(began.elapsed() < TIMEOUT);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(registry.unload(id, TIMEOUT).is_err());
    assert_eq!(value(task.join().unwrap().unwrap()), "7");
    assert!(
        registry
            .invoke(id, export("crash", "void", json!([])), ctx.clone(), TIMEOUT)
            .is_err()
    );
    assert_eq!(registry.list().unwrap()[0].state, "failed");
    registry.shutdown().unwrap();
    let module = registry
        .load(
            host(),
            &dll("ordinary"),
            DllMode::Isolated,
            ctx.clone(),
            TIMEOUT,
        )
        .unwrap();
    assert!(
        registry
            .invoke(
                module.id,
                export("sleep_ms", "i32", json!([{"type":"u32","value":"2000"}])),
                ctx,
                Duration::from_millis(50)
            )
            .is_err()
    );
    assert_eq!(registry.list().unwrap()[0].state, "failed");
    registry.shutdown().unwrap();
}

#[test]
#[ignore = "hosted native runtime acceptance"]
fn injected_cer_versions_snapshots_errors_logs_and_cooperative_cancel() {
    let mut fixture = Fixture::new(false);
    let registry = DllRegistry::default();
    for abi in 1..=3 {
        let script = fixture.context();
        let context = NativeContext::from_script(script.clone());
        let module = registry
            .load(
                host(),
                &dll(&format!("cer-v{abi}")),
                DllMode::Injected,
                context.clone(),
                TIMEOUT,
            )
            .unwrap();
        registry
            .invoke(module.id, DllInvocation::Cer, context.clone(), TIMEOUT)
            .unwrap();
        assert_eq!(fixture.send("get")["value"], 123456 + abi);
        assert!(
            script
                .logs
                .lock()
                .unwrap()
                .iter()
                .any(|s| s.contains("precompiled CER ABI"))
        );
        registry.unload(module.id, TIMEOUT).unwrap();
    }
    for name in ["cer-fail", "cer-v99"] {
        let context = NativeContext::from_script(fixture.context());
        let module = registry
            .load(
                host(),
                &dll(name),
                DllMode::Injected,
                context.clone(),
                TIMEOUT,
            )
            .unwrap();
        assert!(
            registry
                .invoke(module.id, DllInvocation::Cer, context, TIMEOUT)
                .is_err()
        );
        assert!(registry.list().unwrap()[0].error.is_some());
        assert!(registry.list().unwrap()[0].error.is_some());
        registry.unload(module.id, TIMEOUT).unwrap();
    }
    let context = NativeContext::from_script(fixture.context());
    let module = registry
        .load(
            host(),
            &dll("cer-wait"),
            DllMode::Injected,
            context.clone(),
            TIMEOUT,
        )
        .unwrap();
    assert!(
        registry
            .invoke(
                module.id,
                DllInvocation::Cer,
                context,
                Duration::from_millis(80)
            )
            .is_err()
    );
    let _ = registry.wait(module.id, TIMEOUT);
    registry.unload(module.id, TIMEOUT).unwrap();
    fixture.wait_unloaded();
    let x86 = Fixture::new(true);
    assert!(
        registry
            .load(
                host(),
                &dll("ordinary"),
                DllMode::Injected,
                NativeContext::from_script(x86.context()),
                TIMEOUT
            )
            .is_err()
    );
}

#[test]
#[ignore = "hosted native runtime acceptance"]
fn injected_c_call_storage_buffers_and_timeout_wait_do_not_replay() {
    let fixture = Fixture::new(false);
    let registry = DllRegistry::default();
    let context = NativeContext::from_script(fixture.context());
    let module = registry
        .load(
            host(),
            &dll("ordinary"),
            DllMode::Injected,
            context.clone(),
            TIMEOUT,
        )
        .unwrap();
    assert_eq!(
        value(
            registry
                .invoke(
                    module.id,
                    export(
                        "echo_u64",
                        "u64",
                        json!([{"type":"u64","value":"18446744073709551615"}])
                    ),
                    context.clone(),
                    TIMEOUT
                )
                .unwrap()
        ),
        "18446744073709551615"
    );
    assert_eq!(
        value(
            registry
                .invoke(
                    module.id,
                    export(
                        "utf16_length",
                        "u64",
                        json!([{"type":"utf16","value":"中文 hello"}])
                    ),
                    context.clone(),
                    TIMEOUT
                )
                .unwrap()
        ),
        "8"
    );
    let args = json!([{"type":"buffer","direction":"in","size":3,"hex":"010203"},{"type":"u32","value":"3"},{"type":"buffer","direction":"out","size":5},{"type":"u32","value":"5"},{"type":"buffer","direction":"inout","size":2,"hex":"00ff"},{"type":"u32","value":"2"}]);
    let result = registry
        .invoke(
            module.id,
            export("buffers", "void", args),
            context.clone(),
            TIMEOUT,
        )
        .unwrap();
    let DllResult::Export(result) = result else {
        panic!("wrong result")
    };
    assert_eq!(
        result.buffers,
        vec![
            OutputBuffer {
                index: 2,
                hex: "0102030102".into()
            },
            OutputBuffer {
                index: 4,
                hex: "ff00".into()
            }
        ]
    );
    assert!(
        registry
            .invoke(
                module.id,
                export(
                    "delayed_counter",
                    "i32",
                    json!([{"type":"u32","value":"600"}])
                ),
                context.clone(),
                Duration::from_millis(30)
            )
            .is_err()
    );
    assert_eq!(registry.list().unwrap()[0].state, "running");
    assert!(registry.unload(module.id, TIMEOUT).is_err());
    let began = Instant::now();
    loop {
        let info = registry.list().unwrap().remove(0);
        if info.result_available {
            assert_eq!(info.state, "loaded");
            assert_eq!(info.pending_request, None);
            break;
        }
        assert!(began.elapsed() < TIMEOUT);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        value(registry.wait(module.id, TIMEOUT).unwrap().unwrap()),
        "1"
    );
    assert_eq!(
        value(
            registry
                .invoke(
                    module.id,
                    export("counter", "i32", json!([])),
                    context,
                    TIMEOUT
                )
                .unwrap()
        ),
        "2"
    );
    registry.unload(module.id, TIMEOUT).unwrap();
    fixture.wait_unloaded();
}

#[test]
#[ignore = "hosted native runtime acceptance"]
fn disconnect_and_target_exit_preserve_worker_ownership() {
    let mut fixture = Fixture::new(false);
    {
        let registry = DllRegistry::default();
        let ctx = NativeContext::from_script(fixture.context());
        let module = registry
            .load(
                host(),
                &dll("ordinary"),
                DllMode::Injected,
                ctx.clone(),
                TIMEOUT,
            )
            .unwrap();
        assert!(
            registry
                .invoke(
                    module.id,
                    export("sleep_ms", "i32", json!([{"type":"u32","value":"500"}])),
                    ctx,
                    Duration::from_millis(30)
                )
                .is_err()
        );
        // Dropping the controller connection requests cancellation; the target survives.
    }
    fixture.wait_unloaded();
    assert_eq!(fixture.send("get")["value"], 123456);
    let registry = DllRegistry::default();
    let ctx = NativeContext::from_script(fixture.context());
    let module = registry
        .load(
            host(),
            &dll("ordinary"),
            DllMode::Injected,
            ctx.clone(),
            TIMEOUT,
        )
        .unwrap();
    assert!(
        registry
            .invoke(
                module.id,
                export("sleep_ms", "i32", json!([{"type":"u32","value":"1000"}])),
                ctx,
                Duration::from_millis(30)
            )
            .is_err()
    );
    fixture.child.kill().unwrap();
    fixture.child.wait().unwrap();
    assert!(registry.wait(module.id, TIMEOUT).is_err());
    registry.shutdown().unwrap();
}

fn cave(code: u64) -> String {
    format!(
        "[ENABLE]\naobscanregion(hook,{code:X},{:X},B8 07 00 00 00 C3)\nassert(hook,B8 07 00 00 00)\nalloc(cave,512,hook)\nlabel(back)\nregistersymbol(cave)\ncave:\nmov eax,#42\njmp back\nhook:\njmp cave\nback:\n[DISABLE]\nhook:\ndb B8 07 00 00 00\nunregistersymbol(cave)\ndealloc(cave)",
        code + 6
    )
}

#[test]
#[ignore = "hosted native runtime acceptance"]
fn aa_code_caves_execute_and_restore_x86_and_x64() {
    for x86 in [false, true] {
        let mut fixture = Fixture::new(x86);
        let mut runtime = LuaRuntime::new(fixture.context()).unwrap();
        let source = cave(fixture.info["code"].as_u64().unwrap());
        runtime.aa_check(&source).unwrap();
        assert_eq!(fixture.send("execute")["return"], 7);
        for _ in 0..2 {
            let handle = runtime.aa_enable(&source).unwrap();
            assert_eq!(fixture.send("execute")["return"], 42);
            runtime.aa_disable(handle.id).unwrap();
            assert_eq!(fixture.send("execute")["return"], 7);
        }
        assert!(runtime.aa_list().unwrap().is_empty());
    }
}

#[test]
#[ignore = "hosted native runtime acceptance"]
fn ct_and_mixed_lua_use_the_same_runtime_and_cleanup_paths() {
    for x86 in [false, true] {
        let mut fixture = Fixture::new(x86);
        let context = fixture.context();
        let code = fixture.info["code"].as_u64().unwrap();
        let source = format!(
            "[ENABLE]\n{{$lua}}\nif syntaxcheck then checked=true end\nreturn '{code:X}:\\nmov eax,#43'\n{{$asm}}\n[DISABLE]\n{code:X}:\ndb B8 07 00 00 00"
        );
        let mut table = CheatTable::default();
        let id = table.add("mixed", ValueType::U8, "0", None).unwrap();
        table.set(id, "script", &source).unwrap();
        let xml = table.to_xml().unwrap();
        *context.table.lock().unwrap() = CheatTable::parse(&xml).unwrap();
        let mut runtime = LuaRuntime::new(context.clone()).unwrap();
        runtime.aa_check(&source).unwrap();
        assert_eq!(fixture.send("execute")["return"], 7);
        runtime.execute(&format!("local r=getAddressList().getMemoryRecordByID({id}); r.Active=true; r.Active=true; assert(r.Active)"),"activate").unwrap();
        assert_eq!(fixture.send("execute")["return"], 43);
        runtime.set_record_field(id, "script", &source).unwrap();
        assert_eq!(fixture.send("execute")["return"], 7);
        runtime
            .execute(
                &format!("getAddressList().getMemoryRecordByID({id}).Active=true"),
                "activate",
            )
            .unwrap();
        runtime.remove_record(id).unwrap();
        assert_eq!(fixture.send("execute")["return"], 7);
        runtime.aa_enable(&source).unwrap();
        context.cancel.cancel();
        runtime.cleanup().unwrap();
        assert_eq!(fixture.send("execute")["return"], 7);
        assert!(
            !context
                .table
                .lock()
                .unwrap()
                .to_xml()
                .unwrap()
                .contains("disableInfo")
        );
    }
}

#[test]
#[ignore = "hosted native runtime acceptance"]
fn cli_command_file_exit_restores_aa_and_unloads_injected_modules() {
    let mut fixture = Fixture::new(false);
    let mut replacement = Fixture::new(false);
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("中文 patch.cea");
    std::fs::write(&script, cave(fixture.info["code"].as_u64().unwrap())).unwrap();
    let empty_table = dir.path().join("empty.ct");
    CheatTable::default().save(&empty_table).unwrap();
    let verify_restored = dir.path().join("restored.lua");
    std::fs::write(
        &verify_restored,
        format!("assert(readInteger({}) == 1976)", fixture.info["code"]),
    )
    .unwrap();
    let quote = |path: &Path| format!("'{}'", path.display().to_string().replace('\\', "/"));
    let enable = format!(
        "aa enable {}\ndll load {} --mode injected\n",
        quote(&script),
        quote(&dll("ordinary"))
    );
    let commands = dir.path().join("commands.txt");
    std::fs::write(
        &commands,
        format!(
            "aa check {}\n{enable}table load {}\naa list\ndll list\nlua {}\n{enable}attach {}\naa list\ndll list\nattach {}\nlua {}\n{enable}",
            quote(&script), quote(&empty_table), quote(&verify_restored),
            replacement.child.id(), fixture.child.id(), quote(&verify_restored),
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
        .arg(&commands)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    let rows: Vec<Value> = String::from_utf8(result.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(
        rows.iter().filter(|row| **row == json!([])).count(),
        4,
        "table and target replacement must clear both activation and module registries"
    );
    assert_eq!(fixture.send("execute")["return"], 7);
    assert_eq!(replacement.send("execute")["return"], 7);
    fixture.wait_unloaded();
}
