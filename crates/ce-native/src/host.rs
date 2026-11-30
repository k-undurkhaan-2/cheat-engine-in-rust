use ce_core::*;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{BufRead, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};

#[derive(Serialize, Deserialize)]
struct Bootstrap {
    handle: u64,
    dll: PathBuf,
    symbols: BTreeMap<String, u64>,
    table_xml: String,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct HostReport {
    pub error: Option<String>,
    pub logs: Vec<String>,
    pub elapsed_seconds: f64,
    pub resources: ce_core::windows::ResourceUsage,
}
pub fn run_isolated(
    host: &Path,
    dll: &Path,
    context: ScriptContext,
    timeout: Duration,
) -> Result<HostReport> {
    let temporary = tempfile::tempdir()?;
    let report = temporary.path().join("report.json");
    let stdout_path = temporary.path().join("stdout.log");
    let stderr_path = temporary.path().join("stderr.log");
    let mut child = Command::new(host)
        .arg(&report)
        .stdin(Stdio::piped())
        .stdout(File::create(&stdout_path)?)
        .stderr(File::create(&stderr_path)?)
        .spawn()?;
    let result = (|| -> Result<HostReport> {
        let handle = context.memory.duplicate_into(child.id())?;
        let bootstrap = Bootstrap {
            handle,
            dll: dll.canonicalize()?,
            table_xml: context
                .table
                .lock()
                .map_err(|_| invalid("table lock"))?
                .to_xml()?,
            symbols: context
                .symbols
                .read()
                .map_err(|_| invalid("symbol lock"))?
                .clone(),
        };
        let mut input = child
            .stdin
            .take()
            .ok_or_else(|| invalid("host stdin missing"))?;
        serde_json::to_writer(&mut input, &bootstrap).map_err(|e| invalid(e.to_string()))?;
        input.write_all(b"\n")?;
        drop(input);
        let started = Instant::now();
        loop {
            context.check()?;
            if started.elapsed() >= timeout {
                return Err(Error::Script("isolated script timed out".into()));
            }
            if let Some(status) = child.try_wait()? {
                if !status.success() {
                    return Err(Error::Script(format!(
                        "isolated host exited or crashed: {status}"
                    )));
                }
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let mut report: HostReport =
            serde_json::from_reader(File::open(report)?).map_err(|e| invalid(e.to_string()))?;
        for path in [&stdout_path, &stderr_path] {
            use std::io::Read;
            let mut bytes = Vec::new();
            File::open(path)?.take(65536).read_to_end(&mut bytes)?;
            if !bytes.is_empty() {
                report.logs.push(String::from_utf8_lossy(&bytes).into());
            }
        }
        for log in &report.logs {
            context.log(log.clone());
        }
        if let Some(error) = &report.error {
            return Err(Error::Script(error.clone()));
        }
        Ok(report)
    })();
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}
pub fn host_main(report_path: &Path) -> Result<()> {
    ce_core::windows::suppress_fault_dialogs();
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    let bootstrap: Bootstrap = serde_json::from_str(&line).map_err(|e| invalid(e.to_string()))?;
    // The parent duplicated this handle into this process before sending the bootstrap.
    let memory = Arc::new(unsafe { ProcessSession::from_owned_handle(bootstrap.handle)? });
    let context = ScriptContext::new(memory);
    *context.table.lock().map_err(|_| invalid("table lock"))? =
        CheatTable::parse(&bootstrap.table_xml)?;
    *context
        .symbols
        .write()
        .map_err(|_| invalid("symbol lock"))? = bootstrap.symbols;
    let started = Instant::now();
    let before = ce_core::windows::resource_usage();
    let result = crate::run_in_process(&bootstrap.dll, context.clone());
    let mut resources = ce_core::windows::resource_usage();
    resources.cpu_seconds -= before.cpu_seconds;
    let report = HostReport {
        error: result.err().map(|e| e.to_string()),
        logs: context
            .logs
            .lock()
            .map_err(|_| invalid("log lock"))?
            .clone(),
        elapsed_seconds: started.elapsed().as_secs_f64(),
        resources,
    };
    serde_json::to_writer(File::create(report_path)?, &report)
        .map_err(|e| invalid(e.to_string()))?;
    Ok(())
}
