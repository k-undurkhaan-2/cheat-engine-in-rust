use super::*;
use std::{
    collections::BTreeMap,
    sync::mpsc,
    time::{Duration, Instant},
};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}
fn dll(name: &str) -> PathBuf {
    root().join(format!("target/phase4/dlls/{name}.dll"))
}
fn loading(name: &str) -> String {
    format!("loadlibrary({})", quote(&dll(name)))
}
fn u32_at(context: &ScriptContext, address: u64) -> u32 {
    let mut bytes = [0; 4];
    read_exact(&*context.memory, address, &mut bytes).unwrap();
    u32::from_le_bytes(bytes)
}
fn exports(runtime: &mut LuaRuntime, context: &ScriptContext) -> BTreeMap<String, u64> {
    runtime.aa_check(&loading("aa_fixture")).unwrap();
    runtime.aa_enable("registersymbol(AaStopA)\nregistersymbol(AaStopB)\nregistersymbol(AaValue)\nregistersymbol(AaObserved)\nregistersymbol(AaStarted)").unwrap();
    context.symbols.read().unwrap().clone()
}
fn worker(letter: char) -> String {
    format!(
        "[ENABLE]\nalloc(private_{letter},64)\naa_fixture.dll.AaStop{letter}:\ndd 0\ncreatethread(aa_fixture.dll.AaWorker{letter})\n[DISABLE]\naa_fixture.dll.AaStop{letter}:\ndd 1\ndealloc(private_{letter})"
    )
}
fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &to.join(entry.file_name()));
        } else {
            std::fs::copy(entry.path(), to.join(entry.file_name())).unwrap();
        }
    }
}

// Hosted runners can inherit SeDebugPrivilege, which bypasses process DACLs.
// Restrict only this test thread, preserving the process token and other tests.
struct RestrictedCaller;
impl RestrictedCaller {
    fn new() -> Self {
        use windows_sys::Win32::{
            Foundation::{CloseHandle, HANDLE},
            Security::{
                CreateRestrictedToken, DISABLE_MAX_PRIVILEGE, ImpersonateLoggedOnUser,
                TOKEN_DUPLICATE, TOKEN_QUERY,
            },
            System::Threading::{GetCurrentProcess, OpenProcessToken},
        };
        struct Token(HANDLE);
        impl Drop for Token {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    unsafe { CloseHandle(self.0) };
                }
            }
        }
        let mut original = Token(std::ptr::null_mut());
        let mut restricted = Token(std::ptr::null_mut());
        unsafe {
            assert_ne!(
                OpenProcessToken(
                    GetCurrentProcess(),
                    TOKEN_DUPLICATE | TOKEN_QUERY,
                    &mut original.0
                ),
                0,
                "{}",
                std::io::Error::last_os_error()
            );
            assert_ne!(
                CreateRestrictedToken(
                    original.0,
                    DISABLE_MAX_PRIVILEGE,
                    0,
                    std::ptr::null(),
                    0,
                    std::ptr::null(),
                    0,
                    std::ptr::null(),
                    &mut restricted.0,
                ),
                0,
                "{}",
                std::io::Error::last_os_error()
            );
            assert_ne!(
                ImpersonateLoggedOnUser(restricted.0),
                0,
                "{}",
                std::io::Error::last_os_error()
            );
        }
        Self
    }
}
impl Drop for RestrictedCaller {
    fn drop(&mut self) {
        unsafe { windows_sys::Win32::Security::RevertToSelf() };
    }
}

struct Cli {
    child: Child,
    rows: mpsc::Receiver<String>,
}
impl Cli {
    fn new(fixture: &Fixture, cwd: &Path) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_cer"))
            .args(["--pid", &fixture.child.id().to_string(), "--json"])
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        let (sender, rows) = mpsc::channel();
        std::thread::spawn(move || {
            for line in output.lines() {
                if sender.send(line.unwrap()).is_err() {
                    break;
                }
            }
        });
        Self { child, rows }
    }
    fn command(&mut self, command: &str) -> Value {
        writeln!(self.child.stdin.as_mut().unwrap(), "{command}").unwrap();
        let line = self
            .rows
            .recv_timeout(Duration::from_secs(45))
            .expect("CLI response deadline");
        serde_json::from_str(&line).unwrap_or_else(|e| panic!("{command}: {line}: {e}"))
    }
    fn eof(&mut self) {
        self.child.stdin.take();
        let started = Instant::now();
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                assert!(status.success(), "CLI exit: {status}");
                break;
            }
            assert!(
                started.elapsed() < Duration::from_secs(15),
                "CLI cleanup deadline"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
impl Drop for Cli {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
#[ignore = "hosted native runtime acceptance"]
fn script_extensions_and_saved_binary_assets_share_cli_lua_ct_on_x86_x64() {
    for x86 in [false, true] {
        let fixture = Fixture::new(x86);
        let context = fixture.context();
        let mut runtime = LuaRuntime::new(context.clone()).unwrap();
        let dir = tempfile::tempdir().unwrap();
        copy_tree(&root().join("examples/aa/phase7/v0.7.1"), dir.path());
        let path = dir.path().join("data.cea");
        let inactive = if x86 { "64-BIT" } else { "32-BIT" };
        let source = format!(
            "[{inactive}]\ninclude(missing)\nloadbinary(0,missing)\nloadlibrary(missing)\nluacall(error('inactive'))\ncreatethread(0)\ncreatethreadandwait(0)\n[/{inactive}]\n{}",
            std::fs::read_to_string(&path).unwrap()
        );
        runtime
            .aa_check_with_origin(&source, SourceOrigin::file(&path))
            .unwrap();
        assert!(runtime.aa_executions().unwrap().is_empty());
        let handle = runtime
            .aa_enable_with_origin(&source, SourceOrigin::file(&path))
            .unwrap();
        let address = runtime.aa_globals().unwrap()[0].allocation.address;
        assert_eq!(u32_at(&context, address), 9);
        assert_eq!(u32_at(&context, address + 4), 0x04030201);
        let mut architecture = [0];
        read_exact(&*context.memory, address + 8, &mut architecture).unwrap();
        assert_eq!(architecture, [if x86 { 0x20 } else { 0x40 }]);
        std::fs::remove_file(dir.path().join("assets/disabled.bin")).unwrap();
        runtime.aa_disable(handle.id).unwrap();
        assert_eq!(u32_at(&context, address + 4), 0x08070605);
        runtime.cleanup().unwrap();

        copy_tree(&root().join("examples/aa/phase7/v0.7.1"), dir.path());
        let lua_source = std::fs::read_to_string(dir.path().join("data.lua"))
            .unwrap()
            .replace(
                "os.getenv('CER_PHASE71_EXAMPLES') or 'examples/aa/phase7/v0.7.1'",
                &quote(dir.path()),
            );
        runtime
            .execute(&lua_source, "binary data Lua entry")
            .unwrap();
        runtime.cleanup().unwrap();
        let table_path = dir.path().join("compatibility.ct");
        *context.table.lock().unwrap() = CheatTable::load(&table_path).unwrap();
        runtime.execute("local r=getAddressList().getMemoryRecordByID(1); r.Active=true; assert(readInteger(getAddress('compat_data'))==9); r.Active=false", "script extension CT").unwrap();
        runtime.cleanup().unwrap();
        let mut cli = Cli::new(&fixture, dir.path());
        assert_eq!(
            cli.command(&format!("aa check {}", quote(&path)))["valid"],
            true
        );
        let enabled = cli.command(&format!("aa enable {}", quote(&path)));
        assert!(enabled["activation"]["id"].is_u64(), "{enabled}");
        assert_eq!(cli.command("aa executions"), serde_json::json!([]));
        assert_eq!(cli.command("aa libraries"), serde_json::json!([]));
        cli.command(&format!("aa disable {}", enabled["activation"]["id"]));
        if x86 {
            for source in [
                loading("aa_fixture"),
                "createthread(10000)".into(),
                "createthreadandwait(10000)".into(),
            ] {
                assert!(
                    runtime
                        .aa_check(&source)
                        .unwrap_err()
                        .to_string()
                        .contains("native x64")
                );
                runtime.execute(&format!(
                    "local ok,err=autoAssembleCheck([=[{source}]=]); assert(not ok and err:find('native x64',1,true))"
                ), "x86 Lua native rejection").unwrap();
                runtime.set_record_field(1, "script", &source).unwrap();
                assert!(
                    runtime
                        .execute(
                            "getAddressList().getMemoryRecordByID(1).Active=true",
                            "x86 CT native rejection"
                        )
                        .unwrap_err()
                        .to_string()
                        .contains("native x64")
                );
                let rejected = dir.path().join("x86-native.cea");
                std::fs::write(&rejected, source).unwrap();
                let response = cli.command(&format!("aa check {}", quote(&rejected)));
                assert!(response["error"].as_str().unwrap().contains("native x64"));
            }
        }
        cli.eof();
    }
}

#[test]
#[ignore = "hosted native runtime acceptance"]
fn checks_load_reuse_and_retain_libraries_and_qualified_exports() {
    let fixture = Fixture::new(false);
    let context = fixture.context();
    let shared = std::sync::Arc::new(ce_native::NativeAaExecutor::default());
    let mut runtime = LuaRuntime::with_aa_executor(context.clone(), shared.clone()).unwrap();
    runtime
        .aa_check(&loading("aa_fixture").replace(".dll'", "'"))
        .unwrap();
    let first = runtime.aa_libraries().unwrap()[0].clone();
    assert!(first.base > u32::MAX as u64);
    assert_eq!(runtime.aa_executions().unwrap().len(), 1);
    runtime.aa_check(&loading("aa_fixture")).unwrap();
    assert!(
        runtime.aa_executions().unwrap()[1]
            .library
            .as_ref()
            .unwrap()
            .reused
    );
    let alias = dll("aa_fixture").to_string_lossy().to_uppercase();
    runtime
        .aa_check(&format!("loadlibrary('{alias}')"))
        .unwrap();
    assert_eq!(runtime.aa_libraries().unwrap().len(), 1);
    let second_fixture = Fixture::new(false);
    let mut second = LuaRuntime::with_aa_executor(second_fixture.context(), shared).unwrap();
    second.aa_check(&loading("aa_fixture")).unwrap();
    // Loading the same DLL in another target must preserve this target's exports.
    let addresses = exports(&mut runtime, &context);
    second
        .aa_check("alloc(probe,8)\nprobe:\ndq aa_fixture.dll.AaValue")
        .unwrap();
    second.cleanup().unwrap();
    let source = "alloc(export_slots,32)\nregistersymbol(export_slots)\nexport_slots:\ndq aa_fixture.dll.AaValue\ndq \"aa_fixture.dll\".AaValue\ndq AaValue";
    let handle = runtime.aa_enable(source).unwrap();
    let address = context.symbols.read().unwrap()["export_slots"];
    let mut values = [0; 24];
    read_exact(&*context.memory, address, &mut values).unwrap();
    for value in values.as_chunks::<8>().0 {
        assert_eq!(u64::from_le_bytes(*value), addresses["aavalue"]);
    }
    runtime.aa_disable(handle.id).unwrap();
    assert!(
        runtime
            .aa_enable(&format!("{}\ninvalid_opcode", loading("aa_fixture")))
            .is_err()
    );
    let missing = format!(
        "loadlibrary({})",
        quote(&root().join("target/phase7/does-not-exist.dll"))
    );
    assert!(runtime.aa_check(&missing).is_err());
    assert!(
        runtime
            .aa_executions()
            .unwrap()
            .iter()
            .any(|e| e.error.is_some() && !e.active)
    );
    runtime.cleanup().unwrap();
    assert_eq!(runtime.aa_libraries().unwrap()[0].base, first.base);
    assert!(
        context
            .memory
            .modules()
            .unwrap()
            .iter()
            .any(|m| m.base == first.base)
    );
}

#[test]
#[ignore = "hosted native runtime acceptance"]
fn asynchronous_workers_receive_all_stops_before_collective_cleanup() {
    let fixture = Fixture::new(false);
    let context = fixture.context();
    let mut runtime = LuaRuntime::new(context.clone()).unwrap();
    let addresses = exports(&mut runtime, &context);
    let a = runtime.aa_enable(&worker('A')).unwrap();
    let mut table = CheatTable::default();
    let id = table.add("Worker B", ValueType::U8, "0", None).unwrap();
    table.set(id, "script", &worker('B')).unwrap();
    *context.table.lock().unwrap() = table;
    runtime
        .execute(
            &format!("getAddressList().getMemoryRecordByID({id}).Active=true"),
            "native CT worker",
        )
        .unwrap();
    let allocations: Vec<_> = runtime
        .aa_list()
        .unwrap()
        .iter()
        .flat_map(|r| r.allocations.clone())
        .collect();
    assert!(
        runtime
            .aa_executions()
            .unwrap()
            .iter()
            .filter(|e| e.active)
            .count()
            >= 2
    );
    assert!(runtime.aa_list().unwrap().iter().any(|r| r.handle == a));
    runtime.execute(
        "for _,e in ipairs(cer.aaExecutions()) do if e.kind=='create_thread' then local ok,err=pcall(cer.aaWait,e.id,1); assert(not ok and tostring(err):find('timed out',1,true)) end end",
        "Lua explicit wait preserves workers after timeout",
    ).unwrap();
    context.cancel.cancel();
    runtime.cleanup().unwrap();
    assert_eq!(u32_at(&context, addresses["aastopa"]), 1);
    assert_eq!(u32_at(&context, addresses["aastopb"]), 1);
    for allocation in allocations {
        assert!(
            context
                .memory
                .read_into(allocation.address, &mut [0])
                .is_err()
        );
    }
    assert!(runtime.aa_list().unwrap().is_empty());
    assert!(runtime.aa_executions().unwrap().iter().all(|e| !e.active));
    assert_eq!(runtime.aa_libraries().unwrap().len(), 1);
}

#[test]
#[ignore = "hosted native runtime acceptance"]
fn barriers_observe_prior_writes_and_recover_timeout_and_cancellation() {
    let fixture = Fixture::new(false);
    let context = fixture.context();
    let mut runtime = LuaRuntime::new(context.clone()).unwrap();
    let addresses = exports(&mut runtime, &context);
    let source = "[ENABLE]\naa_fixture.dll.AaValue:\ndd 11\ncreatethreadandwait(aa_fixture.dll.AaBarrier,1000)\naa_fixture.dll.AaStopB:\ndd 22\n[DISABLE]\n";
    let handle = runtime.aa_enable(source).unwrap();
    assert_eq!(u32_at(&context, addresses["aaobserved"]), 0x11);
    assert_eq!(u32_at(&context, addresses["aastopb"]), 0x22);
    runtime.aa_disable(handle.id).unwrap();
    for cancelled in [false, true] {
        let script = format!(
            "[ENABLE]\nalloc(after_wait,8)\nregistersymbol(after_wait)\naa_fixture.dll.AaStopA:\ndd 0\ncreatethreadandwait(aa_fixture.dll.AaWorkerA,{})\nafter_wait:\ndq 55\n[DISABLE]\nluacall(stop_count=(stop_count or 0)+1)\naa_fixture.dll.AaStopA:\ndd 1\nunregistersymbol(after_wait)\ndealloc(after_wait)",
            if cancelled { 0 } else { 10 }
        );
        let cancel = context.cancel.clone();
        cancel.reset();
        let signal = cancelled.then(|| {
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(100));
                cancel.cancel();
            })
        });
        assert!(runtime.aa_enable(&script).is_err());
        if let Some(signal) = signal {
            signal.join().unwrap();
        }
        let record = runtime
            .aa_list()
            .unwrap()
            .into_iter()
            .find(|r| r.source == script)
            .unwrap();
        let address = record.allocations[0].address;
        assert_eq!(u32_at(&context, address), 0);
        assert!(runtime.aa_executions().unwrap().iter().any(|e| e.active));
        runtime.aa_disable(record.handle.id).unwrap();
        runtime.aa_disable(record.handle.id).unwrap();
        assert!(context.memory.read_into(address, &mut [0]).is_err());
    }
    // Cleanup uses an override; the cancelled operation's token stays cancelled.
    context.cancel.reset();
    runtime
        .execute("assert(stop_count==2)", "one stop per failed activation")
        .unwrap();
    runtime.cleanup().unwrap();
}

#[test]
#[ignore = "hosted native runtime acceptance"]
fn loader_timeout_and_cancellation_keep_operations_until_observed_completion() {
    let fixture = Fixture::new(false);
    let context = fixture.context();
    let mut runtime = LuaRuntime::new(context.clone()).unwrap();
    let cancel = context.cancel.clone();
    let signal = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        cancel.cancel();
    });
    assert!(
        runtime
            .aa_check(&loading("aa_slow"))
            .unwrap_err()
            .to_string()
            .contains("cancel")
    );
    signal.join().unwrap();
    let operation = runtime.aa_executions().unwrap()[0].clone();
    assert!(operation.active);
    context.cancel.reset();
    assert!(
        runtime
            .aa_wait(operation.id, Some(5000))
            .unwrap()
            .library
            .is_some()
    );
    assert!(
        runtime
            .aa_check(&loading("aa_timeout"))
            .unwrap_err()
            .to_string()
            .contains("timed out")
    );
    let operation = runtime
        .aa_executions()
        .unwrap()
        .into_iter()
        .find(|e| e.active)
        .unwrap();
    assert!(
        runtime
            .aa_wait(operation.id, Some(10000))
            .unwrap()
            .library
            .is_some()
    );
    assert_eq!(runtime.aa_libraries().unwrap().len(), 2);
    runtime.cleanup().unwrap();
    assert_eq!(runtime.aa_libraries().unwrap().len(), 2);
}

#[test]
#[ignore = "hosted native runtime acceptance"]
fn denied_native_thread_start_is_queryable_and_releases_unstarted_aa_resources() {
    struct DeniedStart(ce_native::NativeAaExecutor);
    impl ce_aa::AaExecutor for DeniedStart {
        fn start(
            &self,
            request: &ce_aa::ExecutionInfo,
        ) -> ce_core::Result<ce_aa::ExecutionProgress> {
            // Apply the failure only at the real native start boundary. Planning
            // and module snapshots must retain the runner's normal access.
            let _restricted = RestrictedCaller::new();
            ce_aa::AaExecutor::start(&self.0, request)
        }
        fn poll(
            &self,
            id: u64,
            target: ce_core::ProcessIdentity,
        ) -> ce_core::Result<ce_aa::ExecutionProgress> {
            ce_aa::AaExecutor::poll(&self.0, id, target)
        }
        fn exports(
            &self,
            target: ce_core::ProcessIdentity,
        ) -> ce_core::Result<Vec<ce_aa::ExportSymbol>> {
            ce_aa::AaExecutor::exports(&self.0, target)
        }
        fn forget_exited(&self, target: ce_core::ProcessIdentity) {
            ce_aa::AaExecutor::forget_exited(&self.0, target);
        }
    }
    let mut fixture = Fixture::new(false);
    let context = fixture.context();
    let mut runtime = LuaRuntime::with_aa_executor(
        context.clone(),
        std::sync::Arc::new(DeniedStart(ce_native::NativeAaExecutor::default())),
    )
    .unwrap();
    writeln!(fixture.child.stdin.as_mut().unwrap(), "deny-threads").unwrap();
    let mut line = String::new();
    fixture.output.read_line(&mut line).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&line).unwrap()["ok"], true);
    let source = format!(
        "alloc(private,64)\nregistersymbol(private)\ncreatethread({:X})",
        fixture.code
    );
    let error = runtime.aa_enable(&source).unwrap_err();
    let records = runtime.aa_executions().unwrap();
    assert_eq!(
        records.len(),
        1,
        "failure must occur during native start: {error}"
    );
    assert!(!records[0].active && records[0].error.is_some());
    assert!(runtime.aa_list().unwrap().is_empty());
    assert!(context.symbols.read().unwrap().is_empty());
    runtime.cleanup().unwrap();
}

#[test]
#[ignore = "hosted native runtime acceptance"]
fn native_target_exit_discards_records_without_pid_based_restoration() {
    for exits_in_worker in [false, true] {
        let mut fixture = Fixture::new(false);
        let context = fixture.context();
        let mut runtime = LuaRuntime::new(context.clone()).unwrap();
        exports(&mut runtime, &context);
        runtime.aa_enable(&worker('A')).unwrap();
        if exits_in_worker {
            // Windows may signal the worker before the process finishes exiting.
            // Either call result is valid; the observed exit and cleanup below are required.
            let _ = runtime.aa_enable(
                "alloc(pending_exit,64)\ncreatethreadandwait(aa_fixture.dll.AaExit,1000)",
            );
        } else {
            fixture.child.kill().unwrap();
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while fixture.child.try_wait().unwrap().is_none() {
            assert!(Instant::now() < deadline, "owned target did not exit");
            std::thread::sleep(Duration::from_millis(10));
        }
        let status = fixture.child.wait().unwrap();
        if exits_in_worker {
            assert_eq!(status.code(), Some(91));
        }
        runtime.cleanup().unwrap();
        assert!(runtime.aa_executions().unwrap().is_empty());
        assert!(runtime.aa_libraries().unwrap().is_empty());
        assert!(runtime.aa_list().unwrap().is_empty());
    }
}

#[test]
#[ignore = "hosted native runtime acceptance"]
fn cli_native_queries_wait_eof_table_and_target_changes_share_cleanup() {
    let fixture = Fixture::new(false);
    let replacement = Fixture::new(false);
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("worker.cea");
    std::fs::write(
        &script,
        format!("{}\n{}", loading("aa_fixture"), worker('A')),
    )
    .unwrap();
    let empty = dir.path().join("empty.ct");
    CheatTable::default().save(&empty).unwrap();
    let context = fixture.context();
    for action in ["eof", "table", "target"] {
        let mut cli = Cli::new(&fixture, dir.path());
        let checked = cli.command(&format!("aa check {}", quote(&script)));
        assert_eq!(checked["valid"], true, "{checked}");
        assert_eq!(checked["library_executions"].as_array().unwrap().len(), 1);
        let enabled = cli.command(&format!("aa enable {}", quote(&script)));
        assert!(enabled["activation"]["id"].is_u64(), "{enabled}");
        let active = cli.command("aa list");
        let private = active[0]["allocations"][0]["address"].as_u64().unwrap();
        let executions = cli.command("aa executions");
        let worker = executions
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["kind"] == "create_thread")
            .unwrap();
        let timed = cli.command(&format!("aa wait {} --timeout-ms 1", worker["id"]));
        assert!(timed["error"].as_str().unwrap().contains("timed out"));
        assert!(context.memory.read_into(private, &mut [0]).is_ok());
        let loader = executions
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["kind"] == "load_library")
            .unwrap();
        assert_eq!(
            cli.command(&format!("aa wait {} --timeout-ms 1000", loader["id"]))["state"],
            "completed"
        );
        assert_eq!(cli.command("aa libraries").as_array().unwrap().len(), 1);
        match action {
            "table" => {
                assert!(
                    cli.command(&format!("table load {}", quote(&empty)))
                        .get("error")
                        .is_none()
                );
                assert_eq!(cli.command("aa list"), serde_json::json!([]));
            }
            "target" => {
                assert!(
                    cli.command(&format!("attach {}", replacement.child.id()))
                        .get("error")
                        .is_none()
                );
                assert_eq!(cli.command("aa list"), serde_json::json!([]));
            }
            _ => {}
        }
        cli.eof();
        assert!(context.memory.read_into(private, &mut [0]).is_err());
        assert!(
            context
                .memory
                .modules()
                .unwrap()
                .iter()
                .any(|m| m.name.eq_ignore_ascii_case("aa_fixture.dll"))
        );
    }
}

#[test]
#[ignore = "hosted native runtime acceptance"]
fn failed_cleanup_retains_original_session_and_eof_retries_without_side_effect_replay() {
    let fixture = Fixture::new(false);
    let replacement = Fixture::new(false);
    let context = fixture.context();
    let mut runtime = LuaRuntime::new(context.clone()).unwrap();
    let addresses = exports(&mut runtime, &context);
    runtime.cleanup().unwrap();
    for eof in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("stops.txt");
        let script = dir.path().join("failed-stop.cea");
        // Keep the externally controlled stop flag outside the patch journal.
        // This case tests retry after a Lua error, independently of patch conflicts.
        context
            .memory
            .write(addresses["aastopa"], &0u32.to_le_bytes())
            .unwrap();
        let source=worker('A')
            .replace("aa_fixture.dll.AaStopA:\ndd 0\n", "")
            .replace("aa_fixture.dll.AaStopA:\ndd 1",
                &format!("luacall(local f=assert(io.open({},'a')); f:write('x'); f:close(); error('intentional stop error'))",quote(&marker)));
        std::fs::write(&script, format!("{}\n{source}", loading("aa_fixture"))).unwrap();
        let empty = dir.path().join("empty.ct");
        CheatTable::default().save(&empty).unwrap();
        let mut cli = Cli::new(&fixture, dir.path());
        let enabled = cli.command(&format!("aa enable {}", quote(&script)));
        let id = enabled["activation"]["id"].as_u64().unwrap();
        let record = cli.command("aa list");
        let private = record[0]["allocations"][0]["address"].as_u64().unwrap();
        if eof {
            cli.child.stdin.take();
            let line = cli.rows.recv_timeout(Duration::from_secs(15)).unwrap();
            let retained: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(retained["session_retained"], true);
        } else {
            assert!(
                cli.command(&format!("table load {}", quote(&empty)))
                    .get("error")
                    .is_some()
            );
            assert!(
                cli.command(&format!("attach {}", replacement.child.id()))
                    .get("error")
                    .is_some()
            );
            assert_eq!(
                cli.command("aa list")[0]["target"]["pid"],
                fixture.child.id()
            );
        }
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "x");
        assert!(context.memory.read_into(private, &mut [0]).is_ok());
        context
            .memory
            .write(addresses["aastopa"], &1u32.to_le_bytes())
            .unwrap();
        if !eof {
            assert!(
                cli.command(&format!("aa disable {id}"))
                    .get("error")
                    .is_none()
            );
        }
        cli.eof();
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "x");
        assert!(context.memory.read_into(private, &mut [0]).is_err());
    }
}
