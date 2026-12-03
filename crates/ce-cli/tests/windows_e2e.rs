#![cfg(windows)]
use ce_core::*;
use ce_lua::LuaRuntime;
use serde_json::Value;
use std::{
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Command, Output, Stdio},
    sync::Arc,
    time::Duration,
};

#[test]
fn phase3_cpp_abi_runs_with_both_hosts_and_target_widths() {
    let cache = tempfile::tempdir().unwrap();
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/cpp/phase3_probe.cpp");
    let compiled =
        ce_native::compile(&source, ce_native::BuildProfile::Debug, cache.path()).unwrap();
    for path in targets() {
        let target = Target::start(&path);
        let context = target.context();
        context
            .symbols
            .write()
            .unwrap()
            .insert("fixture_pointer".into(), target.address("pointer_base"));
        ce_native::run_in_process(&compiled.dll, context.clone()).unwrap();
        ce_native::run_isolated(
            Path::new(env!("CARGO_BIN_EXE_cer-script-host")),
            &compiled.dll,
            context,
            Duration::from_secs(20),
        )
        .unwrap();
    }
}

#[test]
fn runtime_selection_is_visible_and_cannot_change_mid_session() {
    let output = Command::new(env!("CARGO_BIN_EXE_cer"))
        .args(["--json", "runtime"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let info: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(info["lua_version"], ce_lua::LUA_VERSION);
    let output = interactive_commands("--lua-version 5.4 runtime\nruntime\nquit\n", true);
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("startup options"));
    assert!(text.contains(ce_lua::LUA_VERSION));
}

struct PointerFixtureMemory {
    process: Arc<ProcessSession>,
    slots: Vec<u64>,
}
impl MemoryAccess for PointerFixtureMemory {
    fn pid(&self) -> u32 {
        self.process.pid()
    }
    fn creation_time(&self) -> Result<u64> {
        self.process.creation_time()
    }
    fn pointer_width(&self) -> usize {
        self.process.pointer_width()
    }
    fn is_alive(&self) -> bool {
        self.process.is_alive()
    }
    fn modules(&self) -> Result<Vec<ModuleInfo>> {
        self.process.modules()
    }
    fn regions(&self) -> Result<Vec<MemoryRegion>> {
        Ok(self
            .slots
            .iter()
            .map(|&base| MemoryRegion {
                base,
                size: self.pointer_width() as u64,
                readable: true,
                writable: true,
                executable: false,
                copy_on_write: Some(false),
                kind: RegionKind::Private,
                win32: None,
            })
            .collect())
    }
    fn read_into(&self, address: u64, bytes: &mut [u8]) -> Result<usize> {
        self.process.read_into(address, bytes)
    }
    fn write(&self, address: u64, bytes: &[u8]) -> Result<usize> {
        self.process.write(address, bytes)
    }
}

#[test]
fn real_pointer_chains_survive_target_restart_and_export_to_ct() {
    for executable in targets() {
        let temp = tempfile::tempdir().unwrap();
        let capture = |target: &Target, name: &str| {
            let process = Arc::new(ProcessSession::open(target.child.id()).unwrap());
            let mut slots = vec![
                target.address("pointer_base"),
                target.address("module_pointer_base"),
                read_pointer(&*process, target.address("pointer_base")).unwrap(),
            ];
            slots.sort_unstable();
            PointerMap::capture(
                &PointerFixtureMemory { process, slots },
                &PointerMapRequest {
                    output: temp.path().join(name),
                    ..Default::default()
                },
                &Cancellation::default(),
                &PointerProgress::default(),
            )
            .unwrap()
        };
        let old_target = Target::start(&executable);
        let old_map = capture(&old_target, "before.cerptrmap");
        let mut request = PointerScanRequest {
            output: temp.path().join("before.cerptr"),
            target: old_target.address("value"),
            max_depth: 2,
            max_offset: 0,
            ..Default::default()
        };
        let old_results = scan_pointers(
            &old_map,
            &request,
            &Cancellation::default(),
            &PointerProgress::default(),
        )
        .unwrap();
        assert_eq!(old_results.info.report.records, 3);
        drop(old_target);
        let new_target = Target::start(&executable);
        let new_map = capture(&new_target, "after.cerptrmap");
        request.output = temp.path().join("after.cerptr");
        request.target = new_target.address("value");
        let results = rescan_pointers(
            &old_results,
            &new_map,
            &request,
            &Cancellation::default(),
            &PointerProgress::default(),
        )
        .unwrap();
        assert_eq!(
            results.info.report.matched,
            1,
            "rows: {:?}; new modules: {:?}",
            results.page(0, 10).unwrap(),
            new_map.info.modules
        );
        assert_eq!(results.info.report.unconfirmed, 2);
        let row = results
            .page(0, 10)
            .unwrap()
            .into_iter()
            .find(|r| r.status == PointerStatus::Matched)
            .unwrap();
        let mut table = CheatTable::default();
        let id = row
            .path
            .add_to_table(&mut table, "Relocated value", ValueType::I32, None)
            .unwrap();
        let path = temp.path().join("pointer.ct");
        table.save(&path).unwrap();
        let context = new_target.context();
        *context.table.lock().unwrap() = CheatTable::load(&path).unwrap();
        assert_eq!(context.read_record(id).unwrap(), "123456");
        context.write_record(id, "765432", true).unwrap();
        assert_eq!(value(&context), 765432);
        context.set_active(id, true).unwrap();
        write_exact(
            &*context.memory,
            new_target.address("value"),
            &654321_i32.to_le_bytes(),
            true,
        )
        .unwrap();
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(value(&context), 765432);
        context.set_active(id, false).unwrap();
    }
}

struct Target {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    info: Value,
}
impl Target {
    fn start(path: &Path) -> Self {
        let mut child = Command::new(path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("start fixture");
        let input = child.stdin.take().unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        Self {
            child,
            input,
            output,
            info: serde_json::from_str(&line).unwrap(),
        }
    }
    fn address(&self, name: &str) -> u64 {
        self.info[name].as_u64().unwrap()
    }
    fn context(&self) -> ScriptContext {
        let context = ScriptContext::new(Arc::new(ProcessSession::open(self.child.id()).unwrap()));
        context
            .symbols
            .write()
            .unwrap()
            .insert("fixture_value".into(), self.address("value"));
        context
    }
    fn command(&mut self, text: &str) -> Value {
        writeln!(self.input, "{text}").unwrap();
        self.input.flush().unwrap();
        let mut line = String::new();
        self.output.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }
}
impl Drop for Target {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
fn targets() -> Vec<PathBuf> {
    let native = PathBuf::from(env!("CARGO_BIN_EXE_cer-test-target"));
    let x86 = std::env::var_os("CER_X86_TARGET")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/i686-pc-windows-msvc/debug/cer-test-target.exe")
        });
    assert!(
        x86.is_file(),
        "Build the x86 fixture before testing: cargo build -p ce-cli --bin cer-test-target --target i686-pc-windows-msvc"
    );
    vec![native, x86]
}
fn value(context: &ScriptContext) -> i32 {
    let mut bytes = [0; 4];
    read_exact(
        &*context.memory,
        context.resolve("fixture_value").unwrap(),
        &mut bytes,
    )
    .unwrap();
    i32::from_le_bytes(bytes)
}

fn interactive_commands(commands: &str, json: bool) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_cer"));
    if json {
        command.arg("--json");
    }
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        // Match the line endings used by the Windows console and PowerShell pipes.
        .write_all(commands.replace('\n', "\r\n").as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}
fn command_rows(output: &Output) -> Vec<Value> {
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn cli_interactive_help_and_version_keep_the_session_open() {
    let output = interactive_commands(
        "cer --help\n--help\ncer.exe -h\ncer scan --help\nhelp table\ncer.exe --version\n--pid invalid\n--json processes\n--commands nested.txt\nquit\n",
        true,
    );
    let rows = command_rows(&output);
    assert_eq!(rows.len(), 10);
    for row in &rows[..3] {
        assert!(row["help"].as_str().unwrap().contains("Usage: cer"));
        assert!(row.get("error").is_none());
    }
    assert!(
        rows[3]["help"]
            .as_str()
            .unwrap()
            .contains("Usage: cer scan")
    );
    assert!(
        rows[4]["help"]
            .as_str()
            .unwrap()
            .contains("Usage: cer table")
    );
    assert!(rows[5]["version"].as_str().unwrap().starts_with("cer "));
    assert!(rows[6]["error"].as_str().unwrap().contains("invalid value"));
    for row in &rows[7..9] {
        assert!(row["error"].as_str().unwrap().contains("startup options"));
    }
    assert_eq!(rows[9]["quit"], true);

    let output = interactive_commands("cer --help\ncer.exe --version\nquit\n", false);
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("cer> Windows process memory scanner and script host"));
    assert!(text.contains("Usage: cer"));
    assert!(text.contains("\"quit\": true"));
    assert!(!text.contains("\"error\""));
    assert!(!text.contains("\"help\""));
}

#[test]
fn cli_interactive_pid_attaches_and_replaces_the_target() {
    let paths = targets();
    let mut first = Target::start(&paths[0]);
    let mut second = Target::start(&paths[1]);
    let output = interactive_commands(
        &format!(
            "--pid {first_pid}\n\
             read {first_value:X} i32\n\
             symbol old_value {first_value:X}\n\
             scan i32 123456 --start {first_value:X} --end {end:X}\n\
             cer.exe --pid {second_pid}\n\
             results\n\
             read old_value i32\n\
             read {second_value:X} i32\n\
             cer --pid {first_pid} write {first_value:X} i32 321 --verify\n\
             read {first_value:X} i32\n\
             --pid {second_pid} write {second_value:X} i32 654 --verify\n\
             --pid invalid\n\
             cer --pid 0 --help\n\
             read {second_value:X} i32\n\
             quit\n",
            first_pid = first.child.id(),
            second_pid = second.child.id(),
            first_value = first.address("value"),
            second_value = second.address("value"),
            end = first.address("value") + 4,
        ),
        true,
    );
    let rows = command_rows(&output);
    assert_eq!(rows.len(), 15);
    assert_eq!(rows[0]["pid"], first.child.id());
    assert_eq!(rows[0]["pointer_width"], 8);
    assert_eq!(rows[1]["value"], "123456");
    assert_eq!(rows[3]["matches"], 1);
    assert_eq!(rows[4]["pid"], second.child.id());
    assert_eq!(rows[4]["pointer_width"], 4);
    assert!(
        rows[5]["error"]
            .as_str()
            .unwrap()
            .contains("run scan first")
    );
    assert!(rows[6].get("error").is_some());
    assert_eq!(rows[7]["value"], "123456");
    assert_eq!(rows[8]["written"], 4);
    assert_eq!(rows[9]["value"], "321");
    assert_eq!(rows[10]["written"], 4);
    assert!(
        rows[11]["error"]
            .as_str()
            .unwrap()
            .contains("invalid value")
    );
    assert!(rows[12].get("help").is_some());
    assert_eq!(rows[13]["value"], "654");
    assert_eq!(rows[14]["quit"], true);
    assert_eq!(first.command("get")["value"], 321);
    assert_eq!(second.command("get")["value"], 654);
}

#[test]
fn cli_batch_accepts_help_and_pid_commands() {
    let mut target = Target::start(Path::new(env!("CARGO_BIN_EXE_cer-test-target")));
    let temp = tempfile::tempdir().unwrap();
    let commands = temp.path().join("commands.txt");
    std::fs::write(
        &commands,
        format!(
            "cer --help\n--pid {pid}\ncer read {address:X} i32\ncer.exe --pid {pid} write {address:X} i32 777 --verify\nquit\nwrite {address:X} i32 888\n",
            pid = target.child.id(),
            address = target.address("value"),
        ),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_cer"))
        .args(["--json", "--commands"])
        .arg(commands)
        .output()
        .unwrap();
    let rows = command_rows(&output);
    assert_eq!(rows.len(), 5);
    assert!(rows[0].get("help").is_some());
    assert_eq!(rows[1]["pid"], target.child.id());
    assert_eq!(rows[2]["value"], "123456");
    assert_eq!(rows[3]["written"], 4);
    assert_eq!(rows[4]["quit"], true);
    assert_eq!(target.command("get")["value"], 777);
}

#[test]
fn windows_page_protections_are_respected() {
    use windows_sys::Win32::System::Memory::*;
    struct Allocation(*mut std::ffi::c_void);
    impl Drop for Allocation {
        fn drop(&mut self) {
            unsafe {
                VirtualFree(self.0, 0, MEM_RELEASE);
            }
        }
    }
    let allocation = Allocation(unsafe {
        VirtualAlloc(
            std::ptr::null(),
            16384,
            MEM_COMMIT | MEM_RESERVE,
            PAGE_READWRITE,
        )
    });
    assert!(!allocation.0.is_null());
    let base = allocation.0 as u64;
    let mut old = 0;
    for (offset, protection) in [
        (4096, PAGE_NOACCESS),
        (8192, PAGE_READWRITE | PAGE_GUARD),
        (12288, PAGE_READONLY),
    ] {
        assert_ne!(
            unsafe {
                VirtualProtect(
                    (base + offset) as *const std::ffi::c_void,
                    4096,
                    protection,
                    &mut old,
                )
            },
            0
        );
    }
    let memory = Arc::new(ProcessSession::open(std::process::id()).unwrap());
    assert!(read_exact(&*memory, base + 4096, &mut [0; 4]).is_err());
    let mut scan = ScanSession::new(
        memory,
        ValueType::U8,
        ScanOptions {
            start: base,
            end: base + 16384,
            writable: Some(true),
            ..ScanOptions::default()
        },
    );
    let stats = scan
        .first(ScanQuery::exact("0"), &Cancellation::default())
        .unwrap();
    assert!(stats.complete);
    assert_eq!(stats.matches, 4096);
}

#[test]
fn real_x64_and_x86_memory_scanning_pointers_and_lifecycle() {
    for (index, path) in targets().iter().enumerate() {
        let mut target = Target::start(path);
        let ctx = target.context();
        assert_eq!(ctx.memory.pointer_width(), if index == 0 { 8 } else { 4 });
        assert_eq!(ctx.memory.pid(), target.child.id());
        assert!(
            ctx.memory
                .modules()
                .unwrap()
                .iter()
                .any(|m| m.name == "cer-test-target.exe")
        );
        let expression = AddressExpr {
            base: format!("{:X}", target.address("pointer_base")),
            offsets: vec![0, 0],
        };
        assert_eq!(
            expression.resolve(&*ctx.memory, &ctx.symbols).unwrap(),
            target.address("value")
        );
        write_exact(
            &*ctx.memory,
            target.address("value"),
            &54321_i32.to_le_bytes(),
            true,
        )
        .unwrap();
        assert_eq!(target.command("get")["value"], 54321);
        let mut scan = ScanSession::new(
            ctx.memory.clone(),
            ValueType::I32,
            ScanOptions {
                start: target.address("base"),
                end: target.address("base") + target.address("size"),
                workers: 4,
                ..ScanOptions::default()
            },
        );
        assert_eq!(
            scan.first(ScanQuery::exact("54321"), &ctx.cancel)
                .unwrap()
                .matches,
            1
        );
        target.command("set 54322");
        assert_eq!(
            scan.next(ScanQuery::mode(ScanMode::Increased), &ctx.cancel)
                .unwrap()
                .matches,
            1
        );
        ctx.freezes
            .set(
                1,
                expression,
                88_i32.to_le_bytes().to_vec(),
                Duration::from_millis(5),
            )
            .unwrap();
        for _ in 0..100 {
            if target.command("get")["value"] == 88 {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(value(&ctx), 88);
        ctx.freezes.remove(1);
        target.child.kill().unwrap();
        target.child.wait().unwrap();
        assert!(!ctx.memory.is_alive());
        assert!(matches!(
            read_exact(&*ctx.memory, target.address("value"), &mut [0; 4]),
            Err(Error::ProcessExited)
        ));
    }
    assert!(ProcessSession::open(0).is_err());
}

#[test]
fn lua_state_table_timer_and_cancellation() {
    let target = Target::start(Path::new(env!("CARGO_BIN_EXE_cer-test-target")));
    let context = target.context();
    let id = context
        .table
        .lock()
        .unwrap()
        .add("Value", ValueType::I32, "fixture_value", None)
        .unwrap();
    let mut lua = LuaRuntime::new(context.clone()).unwrap();
    lua.execute(
        &format!(
            r#"
        assert(readInteger('fixture_value', true) == 123456)
        assert(writeInteger('fixture_value', -42))
        assert(readInteger('fixture_value', true) == -42)
        local list=getAddressList()
        assert(list.Count == 1)
        local record=list.getMemoryRecordByID({id})
        assert(record.Description == 'Value')
        record.Value='99'
        assert(record.Value == '99')
        assert(list[0].ID == {id})
        shared_value=100
        local timer=createTimer(nil, false)
        timer.Interval=1
        timer.OnTimer=function(sender)
          shared_value=shared_value+1
          assert(writeInteger('fixture_value', shared_value))
          sender.destroy()
        end
        timer.Enabled=true
    "#
        ),
        "Lua integration",
    )
    .unwrap();
    assert_eq!(value(&context), 101);
    lua.execute("assert(shared_value == 101)", "persistent state")
        .unwrap();
    lua.execute(
        "local ok, diagnostic=autoAssemble('x'); assert(not ok and type(diagnostic)=='string'); assert(readInteger('fixture_value')==101)",
        "invalid assembly preserves target memory",
    ).unwrap();
    let cancel = context.cancel.clone();
    let timer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(20));
        cancel.cancel();
    });
    assert!(matches!(
        lua.execute("local c=coroutine.create(function() while true do end end); assert(coroutine.resume(c))", "cancellation"),
        Err(Error::Cancelled)
    ));
    timer.join().unwrap();
}

#[test]
fn lua_sleep_stops_when_target_exits() {
    let mut target = Target::start(Path::new(env!("CARGO_BIN_EXE_cer-test-target")));
    let context = target.context();
    let (ready, started) = std::sync::mpsc::channel();
    let task = std::thread::spawn(move || {
        let mut lua = LuaRuntime::new(context).unwrap();
        ready.send(()).unwrap();
        lua.execute("sleep(10000)", "target exit")
    });
    started.recv_timeout(Duration::from_secs(5)).unwrap();
    target.child.kill().unwrap();
    target.child.wait().unwrap();
    assert!(matches!(task.join().unwrap(), Err(Error::ProcessExited)));
}

#[test]
fn ct_lua_enable_disable_preserves_state_without_autorun() {
    let target = Target::start(Path::new(env!("CARGO_BIN_EXE_cer-test-target")));
    let context = target.context();
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/tables/fixture.CT");
    *context.table.lock().unwrap() = CheatTable::load(path).unwrap();
    assert_eq!(value(&context), 123456);
    assert!(context.logs.lock().unwrap().is_empty());
    let mut lua = LuaRuntime::new(context.clone()).unwrap();
    let root = context.table.lock().unwrap().lua_script();
    lua.execute(&root, "root table script").unwrap();
    assert_eq!(context.logs.lock().unwrap().len(), 1);
    lua.execute(
        "local r=getAddressList().getMemoryRecordByID(3); r.Active=true; r.Active=true; assert(r.Active)",
        "enable",
    )
    .unwrap();
    assert_eq!(value(&context), 9001);
    lua.execute(
        "local r=getAddressList().getMemoryRecordByID(3); r.Active=false; assert(not r.Active)",
        "disable",
    )
    .unwrap();
    assert_eq!(value(&context), 123456);
    lua.execute("local r=getAddressList().getMemoryRecordByID(2); r.Active=true; r.Value='34567'; sleep(220); assert(r.Value=='34567' and r.Active); r.Active=false", "update frozen value").unwrap();
    assert_eq!(value(&context), 34567);
}

#[test]
fn cpp_modes_share_sdk_cache_and_target_width() {
    let cache = tempfile::tempdir().unwrap();
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/cpp/api_probe.cpp");
    let compiled =
        ce_native::compile(&source, ce_native::BuildProfile::Debug, cache.path()).unwrap();
    assert!(!compiled.cache_hit);
    let cached = ce_native::compile(&source, ce_native::BuildProfile::Debug, cache.path()).unwrap();
    assert!(cached.cache_hit);
    assert_eq!(cached.dll, compiled.dll);
    for path in targets() {
        let target = Target::start(&path);
        let context = target.context();
        ce_native::run_in_process(&compiled.dll, context.clone()).unwrap();
        assert_eq!(value(&context), 123457);
        ce_native::run_isolated(
            Path::new(env!("CARGO_BIN_EXE_cer-script-host")),
            &compiled.dll,
            context.clone(),
            Duration::from_secs(10),
        )
        .unwrap();
        assert_eq!(value(&context), 123458);
    }
}

#[test]
fn native_compilation_abi_crash_and_timeout_failures() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache");
    let source = dir.path().join("script.cpp");
    std::fs::write(&source, "this is not valid C++").unwrap();
    assert!(ce_native::compile(&source, ce_native::BuildProfile::Debug, &cache).is_err());
    let target = Target::start(Path::new(env!("CARGO_BIN_EXE_cer-test-target")));
    let context = target.context();
    std::fs::write(&source,"#include <cstdint>\nextern \"C\" __declspec(dllexport) std::uint32_t ce_script_abi_version(){return 999;}").unwrap();
    let abi = ce_native::compile(&source, ce_native::BuildProfile::Debug, &cache).unwrap();
    assert!(
        ce_native::run_in_process(&abi.dll, context.clone())
            .unwrap_err()
            .to_string()
            .contains("ABI version")
    );
    std::fs::write(&source,"#include \"cer.hpp\"\n#include <cstdlib>\nint run(const CeApiV1&){std::abort();}\nCER_ENTRY(run)").unwrap();
    let crash = ce_native::compile(&source, ce_native::BuildProfile::Release, &cache).unwrap();
    assert!(
        ce_native::run_isolated(
            Path::new(env!("CARGO_BIN_EXE_cer-script-host")),
            &crash.dll,
            context.clone(),
            Duration::from_secs(5)
        )
        .is_err()
    );
    std::fs::write(&source,"#include \"cer.hpp\"\n#include <windows.h>\nint run(const CeApiV1&){Sleep(10000);return 0;}\nCER_ENTRY(run)").unwrap();
    let hang = ce_native::compile(&source, ce_native::BuildProfile::Release, &cache).unwrap();
    assert!(
        ce_native::run_isolated(
            Path::new(env!("CARGO_BIN_EXE_cer-script-host")),
            &hang.dll,
            context,
            Duration::from_millis(100)
        )
        .unwrap_err()
        .to_string()
        .contains("timed out")
    );
}

#[test]
fn compiler_cache_invalidates_when_included_header_changes() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("script.cpp");
    let header = dir.path().join("value.hpp");
    let cache = dir.path().join("cache");
    std::fs::write(&source,"#include \"cer.hpp\"\n#include \"value.hpp\"\nint run(const CeApiV1&){return RESULT;}\nCER_ENTRY(run)").unwrap();
    std::fs::write(&header, "#define RESULT 0\n").unwrap();
    let first = ce_native::compile(&source, ce_native::BuildProfile::Debug, &cache).unwrap();
    assert!(
        ce_native::compile(&source, ce_native::BuildProfile::Debug, &cache)
            .unwrap()
            .cache_hit
    );
    std::fs::write(&header, "#define RESULT 1\n").unwrap();
    let second = ce_native::compile(&source, ce_native::BuildProfile::Debug, &cache).unwrap();
    assert!(!second.cache_hit);
    assert_ne!(first.dll, second.dll);
}

#[test]
fn cli_batch_scans_edits_saves_and_runs_both_languages() {
    let target = Target::start(Path::new(env!("CARGO_BIN_EXE_cer-test-target")));
    let temp = tempfile::tempdir().unwrap();
    let commands = temp.path().join("workflow.txt");
    let ct = temp.path().join("result.CT");
    let lua = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/lua/read_write.lua")
        .canonicalize()
        .unwrap();
    let cpp = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/cpp/read_write.cpp")
        .canonicalize()
        .unwrap();
    let quote = |path: &Path| format!("'{}'", path.display());
    std::fs::write(&commands,format!("symbol fixture_value {base:X}\nscan i32 123456 --start {base:X} --end {end:X}\nresults --limit 2\nwrite fixture_value i32 777 --verify\nnext --mode changed\ntable add Value i32 fixture_value\ntable save {ct}\nlua {lua}\ncpp {cpp} --mode inproc\ncpp {cpp} --mode isolated\nread fixture_value i32\n",base=target.address("base"),end=target.address("base")+target.address("size"),ct=quote(&ct),lua=quote(&lua),cpp=quote(&cpp))).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_cer"))
        .args([
            "--pid",
            &target.child.id().to_string(),
            "--json",
            "--commands",
        ])
        .arg(&commands)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let rows: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.last().unwrap()["value"], "780");
    assert_eq!(CheatTable::load(ct).unwrap().records().unwrap().len(), 1);
}

fn snapshot_rows(path: &Path) -> Vec<(u64, String, String)> {
    let reader = SnapshotReader::open(path).unwrap();
    reader.verify().unwrap();
    let mut rows = Vec::new();
    reader
        .visit(0, &Cancellation::default(), |s| {
            if reader.manifest.request.mode == SnapshotMode::CandidateWindows {
                let (bytes, valid) =
                    reader.read_window(0, s.window_start, s.window_length as usize)?;
                let hex =
                    |bytes: Vec<u8>| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
                rows.push((s.address, hex(bytes), hex(valid)));
            } else {
                rows.push((s.address, s.bytes, s.valid));
            }
            Ok(())
        })
        .unwrap();
    rows
}

#[test]
fn snapshot_six_modes_match_cli_lua_and_both_cpp_hosts_on_x64_and_x86() {
    let temp = tempfile::tempdir().unwrap();
    for (architecture, path) in targets().iter().enumerate() {
        let target = Target::start(path);
        let ctx = target.context();
        let base = target.address("value");
        for mode in [
            SnapshotMode::ExactPool,
            SnapshotMode::CandidateWindows,
            SnapshotMode::MemoryRegions,
        ] {
            for sampling in [SamplingMode::Fixed, SamplingMode::Rediscover] {
                let dir = temp
                    .path()
                    .join(format!("{architecture}-{mode:?}-{sampling:?}"));
                std::fs::create_dir(&dir).unwrap();
                let options = ScanOptions {
                    start: base,
                    end: base + 4,
                    ..Default::default()
                };
                let source = if mode == SnapshotMode::MemoryRegions {
                    SnapshotSource::Regions { options }
                } else {
                    SnapshotSource::Scan {
                        value_type: ValueType::I32,
                        query: ScanQuery::exact("123456"),
                        options,
                    }
                };
                let mut request = SnapshotRequest::new(dir.join("rust.cersnap"), mode, source);
                request.sampling = sampling;
                if mode == SnapshotMode::CandidateWindows {
                    request.before = Some(8);
                    request.after = Some(8);
                }
                capture_snapshot(&ctx, &request, None, &SnapshotProgress::default()).unwrap();
                let expected = snapshot_rows(&request.output);
                assert_eq!(expected.len(), 1);
                request.output = dir.join("cli.cersnap");
                let config = dir.join("config.json");
                std::fs::write(&config, serde_json::to_vec(&request).unwrap()).unwrap();
                let output = Command::new(env!("CARGO_BIN_EXE_cer"))
                    .args([
                        "--json",
                        "--pid",
                        &target.child.id().to_string(),
                        "snapshot",
                        "capture",
                        "--config",
                    ])
                    .arg(&config)
                    .output()
                    .unwrap();
                command_rows(&output);
                assert_eq!(snapshot_rows(&request.output), expected);
                request.output = dir.join("lua.cersnap");
                let mut lua = LuaRuntime::new(ctx.clone()).unwrap();
                lua.execute(&format!("local r=cer.snapshot.capture([==[{}]==]); assert(r.complete and r.frames_written==1)",serde_json::to_string(&request).unwrap()),"snapshot").unwrap();
                assert_eq!(snapshot_rows(&request.output), expected);
                request.output = dir.join("cpp.cersnap");
                let source = dir.join("snapshot.cpp");
                std::fs::write(&source,format!("#include \"cer.hpp\"\nint run(const CeApiV2& api){{ auto r=cer::capture_snapshot(api,R\"JSON({})JSON\"); return r.complete && r.frames_written==1 ? 0:1; }}\nCER_ENTRY_V2(run)",serde_json::to_string(&request).unwrap())).unwrap();
                let compiled = ce_native::compile(
                    &source,
                    ce_native::BuildProfile::Debug,
                    &temp.path().join("cache"),
                )
                .unwrap();
                ce_native::run_in_process(&compiled.dll, ctx.clone()).unwrap();
                assert_eq!(snapshot_rows(&request.output), expected);
                // The same DLL runs with the same request in an independent host.
                std::fs::rename(&request.output, dir.join("cpp-inproc.cersnap")).unwrap();
                ce_native::run_isolated(
                    Path::new(env!("CARGO_BIN_EXE_cer-script-host")),
                    &compiled.dll,
                    ctx.clone(),
                    Duration::from_secs(30),
                )
                .unwrap();
                assert_eq!(snapshot_rows(&request.output), expected);
            }
        }
    }
}

#[test]
fn snapshot_cpp_v2_native_scan_handles_and_isolated_ct_definitions() {
    let temp = tempfile::tempdir().unwrap();
    let target = Target::start(Path::new(env!("CARGO_BIN_EXE_cer-test-target")));
    let ctx = target.context();
    ctx.table
        .lock()
        .unwrap()
        .add("Snapshot value", ValueType::I32, "fixture_value", None)
        .unwrap();
    for mode in [SnapshotMode::ExactPool, SnapshotMode::CandidateWindows] {
        let mut request = SnapshotRequest::new(
            temp.path().join(format!("{mode:?}.cersnap")),
            mode,
            SnapshotSource::CurrentScan,
        );
        if mode == SnapshotMode::CandidateWindows {
            request.before = Some(4);
            request.after = Some(4);
        }
        let source = temp.path().join("handle.cpp");
        std::fs::write(
            &source,
            format!(
                r#"#include "cer.hpp"
int run(const CeApiV2& api) {{
  const auto& a=api.base; auto base=cer::resolve(a,"fixture_value");
  std::string value="123456";
  CeScanSpec s{{}}; s.value_type=5;s.mode=0;s.start=base;s.end=base+4;s.alignment=4;s.workers=1;
  s.value=reinterpret_cast<const std::uint8_t*>(value.data());s.value_length=value.size();
  std::uint64_t handle=0;cer::check(a.scan_begin(a.context,&s,&handle));
  auto r=cer::capture_snapshot(api,R"JSON({})JSON",handle);
  cer::check(a.scan_close(a.context,handle));
  return r.records==1 && r.complete ? 0:1;
}}
CER_ENTRY_V2(run)"#,
                serde_json::to_string(&request).unwrap()
            ),
        )
        .unwrap();
        let compiled = ce_native::compile(
            &source,
            ce_native::BuildProfile::Debug,
            &temp.path().join("cache"),
        )
        .unwrap();
        ce_native::run_isolated(
            Path::new(env!("CARGO_BIN_EXE_cer-script-host")),
            &compiled.dll,
            ctx.clone(),
            Duration::from_secs(30),
        )
        .unwrap();
        assert_eq!(snapshot_rows(&request.output).len(), 1);
    }
    let mut request = SnapshotRequest::new(
        temp.path().join("table.cersnap"),
        SnapshotMode::CandidateWindows,
        SnapshotSource::Table { ids: vec![] },
    );
    request.before = Some(0);
    request.after = Some(0);
    let source = temp.path().join("table.cpp");
    std::fs::write(&source,format!("#include \"cer.hpp\"\nint run(const CeApiV2& a){{auto r=cer::capture_snapshot(a,R\"JSON({})JSON\");return r.records==1?0:1;}}\nCER_ENTRY_V2(run)",serde_json::to_string(&request).unwrap())).unwrap();
    let compiled = ce_native::compile(
        &source,
        ce_native::BuildProfile::Debug,
        &temp.path().join("cache"),
    )
    .unwrap();
    ce_native::run_isolated(
        Path::new(env!("CARGO_BIN_EXE_cer-script-host")),
        &compiled.dll,
        ctx,
        Duration::from_secs(30),
    )
    .unwrap();
    assert_eq!(snapshot_rows(&request.output)[0].0, target.address("value"));
}

#[test]
fn snapshot_cli_preserves_scan_and_supports_offline_commands() {
    let target = Target::start(Path::new(env!("CARGO_BIN_EXE_cer-test-target")));
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("pool.cersnap");
    let commands = temp.path().join("commands.txt");
    std::fs::write(&commands,format!("scan i32 123456 --start {base:X} --end {end:X}\nsnapshot capture '{dir}' --mode exact-pool\nwrite {base:X} i32 777\nsnapshot capture '{dir}' --mode exact-pool --append\nresults\n",base=target.address("value"),end=target.address("value")+4,dir=dir.display())).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_cer"))
        .args([
            "--json",
            "--pid",
            &target.child.id().to_string(),
            "--commands",
        ])
        .arg(commands)
        .output()
        .unwrap();
    let rows = command_rows(&output);
    assert_eq!(rows.len(), 5);
    let reader = SnapshotReader::open(&dir).unwrap();
    assert_eq!(reader.manifest.frames.len(), 2);
    for action in ["info", "verify"] {
        let output = Command::new(env!("CARGO_BIN_EXE_cer"))
            .args(["--json", "snapshot", action])
            .arg(&dir)
            .output()
            .unwrap();
        command_rows(&output);
    }
    for format in ["csv", "jsonl"] {
        let output = Command::new(env!("CARGO_BIN_EXE_cer"))
            .args(["--json", "snapshot", "export"])
            .arg(&dir)
            .args(["--format", format, "--output"])
            .arg(temp.path().join(format!("out.{format}")))
            .output()
            .unwrap();
        command_rows(&output);
    }
    let output = Command::new(env!("CARGO_BIN_EXE_cer"))
        .args(["--json", "snapshot", "diff"])
        .arg(&dir)
        .arg(&dir)
        .args(["--right-frame", "1", "--output"])
        .arg(temp.path().join("diff.jsonl"))
        .output()
        .unwrap();
    assert_eq!(command_rows(&output)[0]["stats"]["changed"], 1);
}

#[test]
fn isolated_snapshot_crash_keeps_the_last_published_frame() {
    let temp = tempfile::tempdir().unwrap();
    let target = Target::start(Path::new(env!("CARGO_BIN_EXE_cer-test-target")));
    let ctx = target.context();
    let output = temp.path().join("crash.cersnap");
    let mut r = SnapshotRequest::new(
        output.clone(),
        SnapshotMode::ExactPool,
        SnapshotSource::Scan {
            value_type: ValueType::I32,
            query: ScanQuery::exact("123456"),
            options: ScanOptions {
                start: target.address("value"),
                end: target.address("value") + 4,
                ..Default::default()
            },
        },
    );
    r.frames = 2;
    r.interval_ms = 30000;
    let source = temp.path().join("crash.cpp");
    std::fs::write(&source,format!(r#"#include "cer.hpp"
#include <thread>
#include <filesystem>
#include <cstdlib>
#include <chrono>
int run(const CeApiV2& a) {{
  std::thread monitor([]{{while(!std::filesystem::exists(R"PATH({})PATH"))std::this_thread::sleep_for(std::chrono::milliseconds(10));std::abort();}});
  cer::capture_snapshot(a,R"JSON({})JSON"); monitor.join();return 1;
}}
CER_ENTRY_V2(run)"#,output.join("manifest.json").display(),serde_json::to_string(&r).unwrap())).unwrap();
    let compiled = ce_native::compile(
        &source,
        ce_native::BuildProfile::Debug,
        &temp.path().join("cache"),
    )
    .unwrap();
    assert!(
        ce_native::run_isolated(
            Path::new(env!("CARGO_BIN_EXE_cer-script-host")),
            &compiled.dll,
            ctx.clone(),
            Duration::from_secs(20)
        )
        .is_err()
    );
    let reader = SnapshotReader::open(&output).unwrap();
    reader.verify().unwrap();
    assert_eq!(reader.manifest.frames.len(), 1);
    r.frames = 1;
    r.interval_ms = 0;
    r.append = true;
    assert_eq!(
        capture_snapshot(&ctx, &r, None, &SnapshotProgress::default())
            .unwrap()
            .total_frames,
        2
    );
}
