//! Opt-in runtime acceptance. Build examples with scripts/build-phase4-dlls.ps1,
//! then run `cargo test -p ce-cli --test dll_e2e -- --ignored --test-threads=1`.
#![cfg(all(windows, target_arch = "x86_64"))]
use ce_core::{ProcessSession, ScriptContext};
use ce_native::*;
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};
fn dll(name: &str) -> PathBuf {
    let root = std::env::var_os("CER_PHASE4_DLL_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/phase4/dlls"));
    let dll = root.join(format!("{name}.dll"));
    assert!(dll.is_file(), "build DLL examples first: {}", dll.display());
    dll
}
fn host() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_cer-script-host"))
}
fn spec(ty: &str, args: Value) -> CallSpec {
    serde_json::from_value(json!({"version":1,"return_type":ty,"args":args})).unwrap()
}
fn call(mode: DllMode, entry: &str, ty: &str, args: Value) -> CallResult {
    let result = execute_dll(
        host(),
        &dll("ordinary"),
        DllInvocation::Export {
            entry: entry.into(),
            spec: spec(ty, args),
        },
        NativeContext::default(),
        mode,
        Duration::from_secs(10),
    )
    .unwrap();
    match result.invocation {
        DllResult::Export(result) => result,
        _ => panic!("wrong result"),
    }
}
#[test]
#[ignore = "loads native DLLs; explicit phase-4 runtime acceptance only"]
fn ordinary_signatures_values_strings_and_buffers_in_both_hosts() {
    for mode in [DllMode::Isolated, DllMode::Inproc] {
        assert_eq!(
            call(mode, "answer", "i32", json!([]))
                .return_value
                .value
                .as_deref(),
            Some("42")
        );
        assert_eq!(
            call(
                mode,
                "sum6",
                "i64",
                json!(
                    (1..=6)
                        .map(|v| json!({"type":"i64","value":v.to_string()}))
                        .collect::<Vec<_>>()
                )
            )
            .return_value
            .value
            .as_deref(),
            Some("21")
        );
        let mixed = json!([{"type":"i8","value":"-2"},{"type":"u16","value":"10"},{"type":"f32","value":"1.25"},{"type":"f64","value":"2.5"},{"type":"i64","value":"-4"},{"type":"u64","value":"8"}]);
        assert_eq!(
            call(mode, "mixed", "f64", mixed)
                .return_value
                .value
                .as_deref(),
            Some("15.75")
        );
        for (ty, values) in [
            ("i8", ["-128", "127"]),
            ("u8", ["0", "255"]),
            ("i16", ["-32768", "32767"]),
            ("u16", ["0", "65535"]),
            ("i32", ["-2147483648", "2147483647"]),
            ("u32", ["0", "4294967295"]),
            ("i64", ["-9223372036854775808", "9223372036854775807"]),
            ("u64", ["0", "18446744073709551615"]),
        ] {
            for value in values {
                assert_eq!(
                    call(
                        mode,
                        &format!("echo_{ty}"),
                        ty,
                        json!([{"type":ty,"value":value}])
                    )
                    .return_value
                    .value
                    .as_deref(),
                    Some(value)
                );
            }
        }
        for ty in ["f32", "f64"] {
            for value in ["NaN", "inf", "-inf", "-0", "1.25"] {
                assert_eq!(
                    call(
                        mode,
                        &format!("echo_{ty}"),
                        ty,
                        json!([{"type":ty,"value":value}])
                    )
                    .return_value
                    .value
                    .as_deref(),
                    Some(value)
                );
            }
        }
        assert_eq!(
            call(
                mode,
                "echo_u64",
                "u64",
                json!([{"type":"u64","value":"0xffffffffffffffff"}])
            )
            .return_value
            .value
            .as_deref(),
            Some("18446744073709551615")
        );
        assert_eq!(
            call(
                mode,
                "utf8_length",
                "u64",
                json!([{"type":"utf8","value":"中🦀"}])
            )
            .return_value
            .value
            .as_deref(),
            Some("7")
        );
        assert_eq!(
            call(
                mode,
                "utf16_length",
                "u64",
                json!([{"type":"utf16","value":"中🦀"}])
            )
            .return_value
            .value
            .as_deref(),
            Some("3")
        );
        assert_eq!(
            call(mode, "is_null", "i32", json!([{"type":"null"}]))
                .return_value
                .value
                .as_deref(),
            Some("1")
        );
        let result = call(
            mode,
            "buffers",
            "void",
            json!([
                {"type":"buffer","direction":"in","size":2,"hex":"abcd"},{"type":"u32","value":"2"},
                {"type":"buffer","direction":"out","size":4},{"type":"u32","value":"4"},
                {"type":"buffer","direction":"inout","size":3,"hex":"00ff55"},{"type":"u32","value":"3"}
            ]),
        );
        assert_eq!(result.return_value.value, None);
        assert_eq!(
            result.buffers,
            vec![
                OutputBuffer {
                    index: 2,
                    hex: "abcdabcd".into()
                },
                OutputBuffer {
                    index: 4,
                    hex: "ff00aa".into()
                }
            ]
        );
        for _ in 0..10 {
            assert_eq!(
                call(mode, "counter", "i32", json!([]))
                    .return_value
                    .value
                    .as_deref(),
                Some("1")
            );
        }
    }
}

struct Target {
    child: Child,
    info: Value,
}
impl Target {
    fn start(path: &Path) -> Self {
        let mut child = Command::new(path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        Self {
            child,
            info: serde_json::from_str(&line).unwrap(),
        }
    }
    fn context(&self) -> ScriptContext {
        let context = ScriptContext::new(Arc::new(ProcessSession::open(self.child.id()).unwrap()));
        context
            .symbols
            .write()
            .unwrap()
            .insert("fixture_value".into(), self.info["value"].as_u64().unwrap());
        context
    }
}
impl Drop for Target {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
#[test]
#[ignore = "starts x64/x86 fixtures and loads CER DLLs"]
fn cer_v1_v2_v3_both_hosts_and_target_widths() {
    let x86 = std::env::var_os("CER_X86_TARGET")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/i686-pc-windows-msvc/debug/cer-test-target.exe")
        });
    assert!(x86.is_file(), "build the x86 fixture first");
    for target_path in [PathBuf::from(env!("CARGO_BIN_EXE_cer-test-target")), x86] {
        let target = Target::start(&target_path);
        let context = target.context();
        for abi in 1..=3 {
            for mode in [DllMode::Isolated, DllMode::Inproc] {
                let result = execute_dll(
                    host(),
                    &dll(&format!("cer-v{abi}")),
                    DllInvocation::Cer,
                    NativeContext::from_script(context.clone()),
                    mode,
                    Duration::from_secs(10),
                )
                .unwrap();
                assert!(matches!(
                    result.invocation,
                    DllResult::Cer { return_code: 0 }
                ));
            }
        }
        let mut bytes = [0; 4];
        ce_core::read_exact(
            &*context.memory,
            target.info["value"].as_u64().unwrap(),
            &mut bytes,
        )
        .unwrap();
        assert_eq!(i32::from_le_bytes(bytes), 123462);
        for (file, message) in [
            ("cer-v99", "ABI version mismatch"),
            ("cer-fail", "returned 9"),
        ] {
            for mode in [DllMode::Inproc, DllMode::Isolated] {
                let error = execute_dll(
                    host(),
                    &dll(file),
                    DllInvocation::Cer,
                    NativeContext::from_script(context.clone()),
                    mode,
                    Duration::from_secs(10),
                )
                .unwrap_err();
                assert!(error.to_string().contains(message), "{error}");
            }
        }
    }
}

fn cli(args: &[&str], input: Option<&str>) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_cer"));
    // Compiler discovery is deliberately unavailable only in this child, never globally.
    command
        .args(["--json"])
        .args(args)
        .env(
            "PATH",
            format!("{}\\System32", std::env::var("SystemRoot").unwrap()),
        )
        .env("ProgramFiles(x86)", "Z:\\no-compiler-installed")
        .env_remove("VCINSTALLDIR")
        .env_remove("INCLUDE")
        .env_remove("LIB")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().unwrap();
    if let Some(input) = input {
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
    }
    child.wait_with_output().unwrap()
}
fn success(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}
fn quote(path: &Path) -> String {
    format!("\"{}\"", path.to_string_lossy().replace('\\', "/"))
}
#[test]
#[ignore = "executes CLI and DLLs with compiler discovery disabled"]
fn cli_startup_repl_batch_jobs_paths_and_no_compiler() {
    let dir = tempfile::Builder::new()
        .prefix("中文 with spaces ")
        .tempdir()
        .unwrap();
    let library = dir.path().join("普通 library.dll");
    std::fs::copy(dll("ordinary"), &library).unwrap();
    let spec_path = dir.path().join("call spec.json");
    std::fs::write(
        &spec_path,
        serde_json::to_vec(&spec("i32", json!([]))).unwrap(),
    )
    .unwrap();
    for mode in ["isolated", "inproc"] {
        let text = success(cli(
            &[
                "dll",
                "call",
                library.to_str().unwrap(),
                "--entry",
                "answer",
                "--spec",
                spec_path.to_str().unwrap(),
                "--mode",
                mode,
            ],
            None,
        ));
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["result"]["invocation"]["return_value"]["value"], "42");
        let background = success(cli(
            &[
                "dll",
                "call",
                library.to_str().unwrap(),
                "--entry",
                "answer",
                "--spec",
                spec_path.to_str().unwrap(),
                "--mode",
                mode,
                "--background",
            ],
            None,
        ));
        assert!(background.contains("\"running\":true") && background.contains("\"value\":\"42\""));
        let commands = format!(
            "dll call {} --entry answer --spec {} --mode {mode} --background\njobs\nwait\nquit\n",
            quote(&library),
            quote(&spec_path)
        );
        let text = success(cli(&[], Some(&commands)));
        assert!(text.contains("\"value\":\"42\""));
        let batch = dir.path().join("batch.txt");
        std::fs::write(&batch, &commands).unwrap();
        assert!(
            success(cli(&["--commands", batch.to_str().unwrap()], None))
                .contains("\"value\":\"42\"")
        );
        std::fs::write(
            &spec_path,
            serde_json::to_vec(&spec("i32", json!([{"type":"u32","value":"250"}]))).unwrap(),
        )
        .unwrap();
        let commands = format!(
            "dll call {} --entry sleep_ms --spec {} --mode {mode} --background\nwait 50\nstop\nquit\n",
            quote(&library),
            quote(&spec_path)
        );
        let stopped = success(cli(&[], Some(&commands)));
        assert!(
            stopped.contains("\"stopped\":true"),
            "{mode} export cancellation: {stopped}"
        );
        std::fs::write(
            &spec_path,
            serde_json::to_vec(&spec("i32", json!([]))).unwrap(),
        )
        .unwrap();
    }
    // CER startup can run a script that does not require session symbols.
    let target = Target::start(Path::new(env!("CARGO_BIN_EXE_cer-test-target")));
    for mode in ["isolated", "inproc"] {
        let text = success(cli(
            &[
                "--pid",
                &target.child.id().to_string(),
                "dll",
                "run",
                dll("cer-log").to_str().unwrap(),
                "--mode",
                mode,
            ],
            None,
        ));
        assert!(text.contains("\"return_code\":0") && text.contains("precompiled CER startup"));
        let startup = cli(
            &[
                "--pid",
                &target.child.id().to_string(),
                "dll",
                "run",
                dll("cer-fail").to_str().unwrap(),
                "--mode",
                mode,
            ],
            None,
        );
        assert!(!startup.status.success());
        assert!(String::from_utf8_lossy(&startup.stderr).contains("returned 9"));
        let commands = format!(
            "--pid {} symbol fixture_value 0x{:X}\ndll run {} --mode {mode} --background\njobs\nwait\nquit\n",
            target.child.id(),
            target.info["value"].as_u64().unwrap(),
            quote(&dll("cer-v3"))
        );
        assert!(success(cli(&[], Some(&commands))).contains("\"return_code\":0"));
        let cancel = format!(
            "attach {}\ndll run {} --mode {mode} --background\nwait 100\nstop\nquit\n",
            target.child.id(),
            quote(&dll("cer-wait"))
        );
        let stopped = success(cli(&[], Some(&cancel)));
        assert!(
            stopped.contains("\"stopped\":true"),
            "{mode} CER cancellation: {stopped}"
        );
        let batch = dir.path().join("cer batch.txt");
        std::fs::write(&batch, commands).unwrap();
        assert!(
            success(cli(&["--commands", batch.to_str().unwrap()], None))
                .contains("\"return_code\":0")
        );
    }
}

#[test]
#[ignore = "loads/crashes/times out DLLs and tests in-process cancellation"]
fn failures_dependencies_capture_and_cancellation_lifetimes() {
    let dir = tempfile::Builder::new()
        .prefix("相邻 dependencies ")
        .tempdir()
        .unwrap();
    let dependent = dir.path().join("dependent.dll");
    std::fs::copy(dll("dependent"), &dependent).unwrap();
    let invocation = DllInvocation::Export {
        entry: "with_dependency".into(),
        spec: spec("i32", json!([])),
    };
    for mode in [DllMode::Isolated, DllMode::Inproc] {
        assert!(
            execute_dll(
                host(),
                &dependent,
                invocation.clone(),
                NativeContext::default(),
                mode,
                Duration::from_secs(10)
            )
            .unwrap_err()
            .to_string()
            .contains("dependent.dll")
        );
    }
    std::fs::copy(dll("dependency"), dir.path().join("dependency.dll")).unwrap();
    for mode in [DllMode::Isolated, DllMode::Inproc] {
        let before = std::env::current_dir().unwrap();
        let result = execute_dll(
            host(),
            &dependent,
            invocation.clone(),
            NativeContext::default(),
            mode,
            Duration::from_secs(10),
        )
        .unwrap();
        assert_eq!(
            serde_json::to_value(result).unwrap()["invocation"]["return_value"]["value"],
            "73"
        );
        assert_eq!(std::env::current_dir().unwrap(), before);
        assert!(
            execute_dll(
                host(),
                &dll("ordinary"),
                DllInvocation::Export {
                    entry: "missing".into(),
                    spec: spec("void", json!([]))
                },
                NativeContext::default(),
                mode,
                Duration::from_secs(10)
            )
            .is_err()
        );
    }
    let context = NativeContext::default();
    execute_dll(
        host(),
        &dll("ordinary"),
        DllInvocation::Export {
            entry: "streams".into(),
            spec: spec("void", json!([])),
        },
        context.clone(),
        DllMode::Isolated,
        Duration::from_secs(10),
    )
    .unwrap();
    let logs = context.logs.lock().unwrap().join("\n");
    assert!(logs.contains("ordinary stdout") && logs.contains("ordinary stderr"));
    let crash = execute_dll(
        host(),
        &dll("ordinary"),
        DllInvocation::Export {
            entry: "crash".into(),
            spec: spec("void", json!([])),
        },
        NativeContext::default(),
        DllMode::Isolated,
        Duration::from_secs(10),
    );
    assert!(crash.unwrap_err().to_string().contains("crashed"));
    let sleep = DllInvocation::Export {
        entry: "sleep_ms".into(),
        spec: spec("i32", json!([{"type":"u32","value":"400"}])),
    };
    assert!(
        execute_dll(
            host(),
            &dll("ordinary"),
            sleep.clone(),
            NativeContext::default(),
            DllMode::Isolated,
            Duration::from_millis(50)
        )
        .unwrap_err()
        .to_string()
        .contains("timed out")
    );
    let start = Instant::now();
    let result = execute_dll(
        host(),
        &dll("ordinary"),
        sleep,
        NativeContext::default(),
        DllMode::Inproc,
        Duration::from_millis(100),
    );
    assert!(matches!(result, Err(ce_core::Error::Cancelled)));
    assert!(start.elapsed() >= Duration::from_millis(400));
    // An unloaded DLL can be renamed and deleted after every synchronous call.
    std::fs::rename(&dependent, dir.path().join("released.dll")).unwrap();
    std::fs::remove_file(dir.path().join("released.dll")).unwrap();
}
