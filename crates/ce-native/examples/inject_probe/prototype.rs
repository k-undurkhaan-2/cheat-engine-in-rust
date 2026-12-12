use ce_core::{Result, invalid};
use ce_native::remote;
use remote::Remote;
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc::{self, Receiver},
    thread::JoinHandle,
    time::{Duration, Instant},
};

const BLOCK_SIZE: usize = 176;
#[repr(C)]
struct Block {
    version: u32,
    size: u32,
    operation: u32,
    requested_pid: u32,
    address: u64,
    expected: i32,
    replacement: i32,
    executed_pid: u32,
    before: i32,
    after: i32,
    status: u32,
    log: [u8; 128],
}
impl Block {
    fn encode_request(pid: u32, address: u64, operation: u32) -> [u8; BLOCK_SIZE] {
        let mut bytes = [0u8; BLOCK_SIZE];
        for (offset, value) in [
            (0, 1),
            (4, BLOCK_SIZE as u32),
            (8, operation),
            (12, pid),
            (24, 123456),
            (28, 654321),
            (44, u32::MAX),
        ] {
            bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        bytes[16..24].copy_from_slice(&address.to_le_bytes());
        bytes
    }
    fn result(bytes: &[u8]) -> Result<Value> {
        if bytes.len() != BLOCK_SIZE {
            return Err(invalid("probe block size mismatch"));
        }
        let word = |offset| u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap());
        if word(0) != 1 || word(4) != BLOCK_SIZE as u32 {
            return Err(invalid("probe protocol version/size mismatch"));
        }
        let log = &bytes[48..];
        Ok(
            json!({"version":word(0),"executed_pid":word(32),"before":word(36) as i32,"after":word(40) as i32,"status":word(44),"log":String::from_utf8_lossy(&log[..log.iter().position(|b| *b==0).unwrap_or(log.len())])}),
        )
    }
}

struct Target {
    child: Child,
    input: ChildStdin,
    lines: Receiver<std::io::Result<String>>,
    reader: Option<JoinHandle<()>>,
}
impl Target {
    fn start(path: &Path) -> Result<Self> {
        let mut child = Command::new(path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()?;
        let input = child.stdin.take().unwrap();
        let output = child.stdout.take().unwrap();
        let (send, lines) = mpsc::channel();
        let reader = std::thread::spawn(move || {
            for line in BufReader::new(output).lines() {
                if send.send(line).is_err() {
                    break;
                }
            }
        });
        Ok(Self {
            child,
            input,
            lines,
            reader: Some(reader),
        })
    }
    fn response(&self, timeout: Duration) -> Result<Value> {
        let line = self
            .lines
            .recv_timeout(timeout)
            .map_err(|e| invalid(format!("fixture response: {e}")))??;
        serde_json::from_str(&line).map_err(|e| invalid(e.to_string()))
    }
    fn command(&mut self, command: &str, timeout: Duration) -> Result<Value> {
        writeln!(self.input, "{command}")?;
        self.input.flush()?;
        self.response(timeout)
    }
    fn reap(&mut self) -> Result<()> {
        if self.child.try_wait()?.is_none() {
            self.child.kill()?;
        }
        self.child.wait()?;
        if let Some(reader) = self.reader.take() {
            reader
                .join()
                .map_err(|_| invalid("fixture reader panicked"))?;
        }
        Ok(())
    }
}
impl Drop for Target {
    fn drop(&mut self) {
        let _ = self.reap();
    }
}

fn normalized(path: &Path) -> String {
    let text = path
        .to_string_lossy()
        .replace('/', "\\")
        .to_ascii_lowercase();
    if let Some(unc) = text.strip_prefix("\\\\?\\unc\\") {
        format!("\\\\{unc}")
    } else {
        text.strip_prefix("\\\\?\\").unwrap_or(&text).to_owned()
    }
}

pub fn run() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let mut target_path = PathBuf::from("target/debug/cer-test-target.exe");
    let mut dll = None;
    let mut scenario = "success".to_owned();
    let mut timeout = Duration::from_secs(5);
    while let Some(arg) = args.next() {
        if arg == "--help" {
            println!(
                "inject_probe --dll <probe.dll> [--target <cer-test-target.exe>] [--timeout-ms <positive integer>] [--scenario success|load-failure|missing-export|target-exit|timeout]\nStarts and reaps its own x64 fixture; accepts no PID. Not a CER injected host."
            );
            return Ok(());
        }
        let value = args.next().ok_or_else(|| invalid("missing option value"))?;
        match arg.to_str() {
            Some("--target") => target_path = PathBuf::from(value),
            Some("--dll") => dll = Some(PathBuf::from(value)),
            Some("--scenario") => scenario = value.to_string_lossy().into_owned(),
            Some("--timeout-ms") => {
                timeout = Duration::from_millis(
                    value
                        .to_string_lossy()
                        .parse()
                        .map_err(|_| invalid("invalid timeout"))?,
                )
            }
            _ => return Err(invalid("unknown prototype option")),
        }
    }
    if timeout.is_zero() {
        return Err(invalid("timeout must be positive"));
    }
    if ![
        "success",
        "load-failure",
        "missing-export",
        "target-exit",
        "timeout",
    ]
    .contains(&scenario.as_str())
    {
        return Err(invalid("unknown scenario"));
    }
    if target_path.file_name().and_then(|n| n.to_str()) != Some("cer-test-target.exe") {
        return Err(invalid("prototype only starts cer-test-target.exe"));
    }
    let dll = ce_native::validate_dll(&dll.ok_or_else(|| invalid("--dll is required"))?)?;
    let mut target = Target::start(&target_path.canonicalize()?)?;
    let pid = target.child.id();
    let result = exercise(&mut target, &dll, &scenario, timeout);
    // On ANY error (including an uncertain thread), process exit owns the remaining
    // remote allocation/module cleanup. Never free memory under a running thread.
    let cleanup = target.reap();
    match (result, cleanup) {
        (Ok(mut evidence), Ok(())) => {
            evidence["target_reaped"] = json!(true);
            println!("{evidence}");
            Ok(())
        }
        (Err(error), Ok(())) => {
            println!(
                "{}",
                json!({"scenario":scenario,"target_pid":pid,"target_reaped":true,"remaining_remote_resources":"reclaimed by process exit","error":error.to_string()})
            );
            Err(error)
        }
        (_, Err(error)) => Err(invalid(format!(
            "failed to reap owned fixture {pid}: {error}"
        ))),
    }
}

fn exercise(target: &mut Target, dll: &Path, scenario: &str, timeout: Duration) -> Result<Value> {
    let info = target.response(timeout)?;
    let pid = target.child.id();
    if info["pid"] != pid || info["pointer_width"] != 8 {
        return Err(invalid("fixture identity/x64 check failed"));
    }
    let address = info["value"]
        .as_u64()
        .ok_or_else(|| invalid("fixture value address missing"))?;
    let mut remote = Remote::open(pid)?;
    let name = dll
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| invalid("invalid DLL filename"))?;
    if remote
        .modules()?
        .iter()
        .any(|m| m.name.eq_ignore_ascii_case(name))
    {
        return Err(invalid("probe is already loaded"));
    }
    let loader = remote.resolve("kernel32.dll", "LoadLibraryW")?;
    let unloader = remote.resolve("kernel32.dll", "FreeLibrary")?;
    let load_path = if scenario == "load-failure" {
        dll.with_file_name(format!("cer-missing-probe-{pid}.dll"))
    } else {
        dll.to_owned()
    };
    if scenario == "load-failure" && load_path.exists() {
        return Err(invalid("load-failure fixture path unexpectedly exists"));
    }
    let path_bytes: Vec<u8> = load_path
        .to_string_lossy()
        .encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect();
    let path_address = remote.allocate(&path_bytes)?;
    let _loader_exit_code = remote.thread(loader, path_address, timeout)?;
    // GetExitCodeThread is DWORD, never a 64-bit HMODULE. Enumerate after the load.
    let module = remote
        .modules()?
        .into_iter()
        .find(|m| normalized(&m.path) == normalized(&load_path))
        .ok_or_else(|| {
            invalid(format!(
                "remote loader did not load {}",
                load_path.display()
            ))
        })?;
    let entry = remote.resolve(
        &module.name,
        if scenario == "missing-export" {
            "ce_probe_missing"
        } else {
            "ce_probe_main"
        },
    )?;
    let operation = match scenario {
        "timeout" => 1,
        "target-exit" => 2,
        _ => 0,
    };
    let data = remote.allocate(&Block::encode_request(pid, address, operation))?;
    let call = remote.thread(entry, data, timeout);
    if scenario == "target-exit" {
        // ExitProcess may signal the remote thread before signaling the process.
        // Observe the owned child, not a partially written probe result block.
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = target.child.try_wait()? {
                if status.code() != Some(90) {
                    return Err(invalid(format!("unexpected exit-probe status: {status}")));
                }
                return Err(invalid("target exited during remote call"));
            }
            if Instant::now() >= deadline {
                return Err(invalid(format!("exit probe did not finish: {call:?}")));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    let code = call?;
    let result = Block::result(&remote.read(data, BLOCK_SIZE)?)?;
    if code != 0
        || result["status"] != 0
        || result["executed_pid"] != pid
        || result["before"] != 123456
        || result["after"] != 654321
    {
        return Err(invalid(format!("probe result failed: {result}")));
    }
    if remote.thread(unloader, module.base, timeout)? == 0 {
        return Err(invalid("FreeLibrary failed in target"));
    }
    if remote
        .modules()?
        .iter()
        .any(|m| m.base == module.base || normalized(&m.path) == normalized(dll))
    {
        return Err(invalid("probe remains loaded"));
    }
    let freed = remote.release()?;
    let response = target.command("get", timeout)?;
    if response["value"] != 654321 {
        return Err(invalid(
            "fixture did not respond with modified value after unload",
        ));
    }
    Ok(
        json!({"scenario":scenario,"target_pid":pid,"probe":result,"dll_unloaded":true,"target_response":response,"remote_allocations_freed":freed,"remote_threads_completed":remote.threads_completed}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn protocol_layout_and_wire_bytes_match_cpp() {
        assert_eq!(std::mem::size_of::<Block>(), BLOCK_SIZE);
        assert_eq!(std::mem::offset_of!(Block, address), 16);
        assert_eq!(std::mem::offset_of!(Block, log), 48);
        let b = Block::encode_request(42, 0x123456789abcdef0, 0);
        assert_eq!(
            u64::from_le_bytes(b[16..24].try_into().unwrap()),
            0x123456789abcdef0
        );
        assert_eq!(Block::result(&b).unwrap()["status"], u32::MAX);
        assert!(Block::result(&b[..100]).is_err());
    }
}
