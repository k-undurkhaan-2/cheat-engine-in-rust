use crate::{CallSpec, DllInvocation, DllResult, NativeContext};
use ce_core::*;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};

pub const HOST_PROTOCOL_VERSION: u32 = 1;
const MAX_PROTOCOL_BYTES: u64 = 128 * 1024 * 1024;
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Bootstrap {
    version: u32,
    dll: PathBuf,
    call: BootstrapCall,
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum BootstrapCall {
    Cer {
        handle: u64,
        symbols: BTreeMap<String, u64>,
        table_xml: String,
    },
    Export {
        entry: String,
        spec: CallSpec,
    },
}
#[derive(Debug, Serialize, Deserialize)]
pub struct HostReport {
    pub version: u32,
    pub result: Option<DllResult>,
    pub error: Option<String>,
    pub logs: Vec<String>,
    pub elapsed_seconds: f64,
    pub resources: ce_core::windows::ResourceUsage,
}

/// Backward-compatible CER-only entry point.
pub fn run_isolated(
    host: &Path,
    dll: &Path,
    context: ScriptContext,
    timeout: Duration,
) -> Result<HostReport> {
    run_dll_isolated(
        host,
        dll,
        DllInvocation::Cer,
        NativeContext::from_script(context),
        timeout,
    )
}

struct OwnedChild(Child);
impl Drop for OwnedChild {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}

pub fn run_dll_isolated(
    host: &Path,
    dll: &Path,
    invocation: DllInvocation,
    context: NativeContext,
    timeout: Duration,
) -> Result<HostReport> {
    if timeout.is_zero() {
        return Err(invalid("timeout must be positive"));
    }
    context.check()?;
    invocation.validate()?;
    let dll = crate::validate_dll(dll)?;
    if matches!(invocation, DllInvocation::Cer) && context.script.is_none() {
        return Err(invalid("CER DLL execution requires an attached process"));
    }
    let temporary = tempfile::tempdir()?;
    let report_path = temporary.path().join("report.json");
    let stdout_path = temporary.path().join("stdout.log");
    let stderr_path = temporary.path().join("stderr.log");
    let mut child = OwnedChild(
        Command::new(host)
            .arg(&report_path)
            .stdin(Stdio::piped())
            .stdout(File::create(&stdout_path)?)
            .stderr(File::create(&stderr_path)?)
            .spawn()?,
    );
    let started = Instant::now();
    let result = (|| -> Result<HostReport> {
        let cer = matches!(invocation, DllInvocation::Cer);
        let call = match invocation {
            DllInvocation::Cer => {
                let script = context.script.as_ref().unwrap();
                BootstrapCall::Cer {
                    handle: script.memory.duplicate_into(child.0.id())?,
                    table_xml: script
                        .table
                        .lock()
                        .map_err(|_| invalid("table lock"))?
                        .to_xml()?,
                    symbols: script
                        .symbols
                        .read()
                        .map_err(|_| invalid("symbol lock"))?
                        .clone(),
                }
            }
            DllInvocation::Export { entry, spec } => BootstrapCall::Export { entry, spec },
        };
        let bytes = serde_json::to_vec(&Bootstrap {
            version: HOST_PROTOCOL_VERSION,
            dll,
            call,
        })
        .map_err(|e| invalid(e.to_string()))?;
        if bytes.len() as u64 > MAX_PROTOCOL_BYTES {
            return Err(invalid("host bootstrap exceeds 128 MiB"));
        }
        let mut input = child
            .0
            .stdin
            .take()
            .ok_or_else(|| invalid("host stdin missing"))?;
        // Writing a large spec must not block the parent's timeout/cancellation loop.
        let writer = std::thread::spawn(move || input.write_all(&bytes));
        let wait = (|| -> Result<()> {
            loop {
                context.check()?;
                if started.elapsed() >= timeout {
                    return Err(Error::Script("isolated script timed out".into()));
                }
                if let Some(status) = child.0.try_wait()? {
                    if !status.success() {
                        return Err(Error::Script(format!(
                            "isolated host exited or crashed: {status}"
                        )));
                    }
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        })();
        if wait.is_err() {
            let _ = child.0.kill();
            let _ = child.0.wait();
        }
        let written = writer
            .join()
            .map_err(|_| invalid("host bootstrap writer panicked"));
        wait?;
        written??;
        let mut bytes = Vec::new();
        File::open(&report_path)?
            .take(MAX_PROTOCOL_BYTES + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_PROTOCOL_BYTES {
            return Err(invalid("host report exceeds 128 MiB"));
        }
        let report: HostReport = serde_json::from_slice(&bytes)
            .map_err(|e| invalid(format!("invalid host report: {e}")))?;
        if report.version != HOST_PROTOCOL_VERSION {
            return Err(invalid("host protocol version mismatch"));
        }
        for log in &report.logs {
            context.log(log.clone())?;
        }
        if let Some(error) = &report.error {
            return Err(Error::Script(error.clone()));
        }
        if !matches!(
            (&report.result, cer),
            (Some(DllResult::Cer { .. }), true) | (Some(DllResult::Export(_)), false)
        ) {
            return Err(invalid("host result does not match invocation"));
        }
        Ok(report)
    })();
    // Reap before reading streams or removing the temporary directory, including on errors.
    drop(child);
    let mut captured = Vec::new();
    for (label, path) in [("stdout", stdout_path), ("stderr", stderr_path)] {
        let mut bytes = Vec::new();
        File::open(path)?.take(65537).read_to_end(&mut bytes)?;
        if !bytes.is_empty() {
            let truncated = bytes.len() > 65536;
            bytes.truncate(65536);
            let log = format!(
                "{label}: {}{}",
                String::from_utf8_lossy(&bytes),
                if truncated {
                    "\n[truncated at 64 KiB]"
                } else {
                    ""
                }
            );
            context.log(log.clone())?;
            captured.push(log);
        }
    }
    result.map(|mut report| {
        report.logs.extend(captured);
        report
    })
}

pub fn host_main(report_path: &Path) -> Result<()> {
    ce_core::windows::suppress_fault_dialogs();
    let mut bytes = Vec::new();
    std::io::stdin()
        .lock()
        .take(MAX_PROTOCOL_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_PROTOCOL_BYTES {
        return Err(invalid("host bootstrap exceeds 128 MiB"));
    }
    let bootstrap: Bootstrap =
        serde_json::from_slice(&bytes).map_err(|e| invalid(e.to_string()))?;
    if bootstrap.version != HOST_PROTOCOL_VERSION {
        return Err(invalid("host protocol version mismatch"));
    }
    let (invocation, context) = match bootstrap.call {
        BootstrapCall::Cer {
            handle,
            symbols,
            table_xml,
        } => {
            // This handle was duplicated into this child; no parent callback pointers cross IPC.
            let memory = Arc::new(unsafe { ProcessSession::from_owned_handle(handle)? });
            let script = ScriptContext::new(memory);
            *script.table.lock().map_err(|_| invalid("table lock"))? =
                CheatTable::parse(&table_xml)?;
            *script.symbols.write().map_err(|_| invalid("symbol lock"))? = symbols;
            (DllInvocation::Cer, NativeContext::from_script(script))
        }
        BootstrapCall::Export { entry, spec } => (
            DllInvocation::Export { entry, spec },
            NativeContext::default(),
        ),
    };
    let started = Instant::now();
    let before = ce_core::windows::resource_usage();
    let result = crate::invoke_dll(&bootstrap.dll, &invocation, context.clone());
    let mut resources = ce_core::windows::resource_usage();
    resources.cpu_seconds -= before.cpu_seconds;
    let (result, error) = match result {
        Ok(value) => (Some(value), None),
        Err(e) => (None, Some(e.to_string())),
    };
    let report = HostReport {
        version: HOST_PROTOCOL_VERSION,
        result,
        error,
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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn export_bootstrap_has_no_target_handle_or_pointer() {
        let value = serde_json::json!({"version":1,"dll":"sample.dll","call":{"kind":"export","entry":"test","spec":{"version":1,"return_type":"i32","args":[{"type":"null"}]}}});
        let bootstrap: Bootstrap = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(bootstrap).unwrap(), value);
        let mut invalid = value;
        invalid["call"]["handle"] = 123.into();
        assert!(serde_json::from_value::<Bootstrap>(invalid).is_err());
    }
    #[test]
    fn typed_result_round_trip_preserves_u64_and_output_indices() {
        let value = serde_json::json!({"kind":"export","return_value":{"type":"u64","value":"18446744073709551615"},"buffers":[{"index":4,"hex":"00ff"}]});
        let result: DllResult = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(result).unwrap(), value);
    }
}
