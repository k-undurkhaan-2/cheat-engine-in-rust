use ce_core::{Cancellation, Error, Result, ScriptContext, invalid};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use crate::{CallResult, CallSpec};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum DllInvocation {
    Cer,
    Export { entry: String, spec: CallSpec },
}

impl DllInvocation {
    pub fn validate(&self) -> Result<()> {
        if let Self::Export { entry, spec } = self {
            if entry.is_empty() || entry.contains('\0') {
                return Err(invalid("export name must be nonempty and contain no NUL"));
            }
            spec.validate()?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DllResult {
    Cer { return_code: i32 },
    Export(CallResult),
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DllMode {
    Isolated,
    Inproc,
    Injected,
}
impl std::str::FromStr for DllMode {
    type Err = Error;
    fn from_str(value: &str) -> Result<Self> {
        match value {
            "isolated" => Ok(Self::Isolated),
            "inproc" => Ok(Self::Inproc),
            "injected" => Ok(Self::Injected),
            _ => Err(invalid("mode must be inproc, isolated or injected")),
        }
    }
}

/// Cancellation and logs also exist for calls with no attached process.
#[derive(Clone, Default)]
pub struct NativeContext {
    pub cancel: Cancellation,
    pub logs: Arc<Mutex<Vec<String>>>,
    pub script: Option<ScriptContext>,
}
impl NativeContext {
    pub fn from_script(script: ScriptContext) -> Self {
        Self {
            cancel: script.cancel.clone(),
            logs: script.logs.clone(),
            script: Some(script),
        }
    }
    pub fn check(&self) -> Result<()> {
        self.cancel.check()?;
        if let Some(script) = &self.script {
            script.check()?;
        }
        Ok(())
    }
    pub(crate) fn log(&self, text: String) -> Result<()> {
        let mut logs = self.logs.lock().map_err(|_| invalid("log lock"))?;
        if logs.len() < 10000 {
            logs.push(text);
        }
        Ok(())
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct DllReport {
    pub dll: PathBuf,
    pub mode: DllMode,
    pub execution_seconds: f64,
    pub invocation: DllResult,
}

/// Read only the bounded PE headers. No DLL initialization runs during validation.
pub fn validate_dll(path: &Path) -> Result<PathBuf> {
    validate_pe(path).map_err(|e| invalid(format!("DLL {}: {e}", path.display())))
}
fn validate_pe(path: &Path) -> Result<PathBuf> {
    let path = path.canonicalize()?;
    let mut file = File::open(&path)?;
    if !file.metadata()?.is_file() {
        return Err(invalid("DLL path is not a regular file"));
    }
    let length = file.metadata()?.len();
    let mut dos = [0u8; 64];
    file.read_exact(&mut dos)
        .map_err(|_| invalid(format!("invalid DLL PE header: {}", path.display())))?;
    if &dos[..2] != b"MZ" {
        return Err(invalid("DLL has no DOS/PE signature"));
    }
    let offset = u32::from_le_bytes(dos[60..64].try_into().unwrap()) as u64;
    if offset < 64 || offset.checked_add(26).is_none_or(|end| end > length) {
        return Err(invalid("DLL PE header offset is out of bounds"));
    }
    file.seek(SeekFrom::Start(offset))?;
    let mut pe = [0u8; 26];
    file.read_exact(&mut pe)?;
    if &pe[..4] != b"PE\0\0" {
        return Err(invalid("DLL has no PE signature"));
    }
    let machine = u16::from_le_bytes(pe[4..6].try_into().unwrap());
    let optional_size = u16::from_le_bytes(pe[20..22].try_into().unwrap()) as u64;
    let flags = u16::from_le_bytes(pe[22..24].try_into().unwrap());
    let magic = u16::from_le_bytes(pe[24..26].try_into().unwrap());
    if machine != 0x8664 || magic != 0x20b {
        return Err(invalid(format!(
            "DLL must be x64 PE32+ (machine=0x{machine:04X})"
        )));
    }
    if flags & 0x2000 == 0 {
        return Err(invalid("PE image is not a DLL"));
    }
    if optional_size < 112 || offset + 24 + optional_size > length {
        return Err(invalid("truncated DLL optional header"));
    }
    Ok(path)
}

pub(crate) fn load_dll(path: &Path) -> Result<libloading::Library> {
    if !cfg!(target_arch = "x86_64") {
        return Err(invalid("native DLL execution requires an x64 host"));
    }
    let path = validate_dll(path)?;
    use libloading::os::windows::{
        LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, Library,
    };
    // A script is trusted native code. The owning Library stays alive until the call returns.
    unsafe {
        Library::load_with_flags(
            &path,
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
        )
    }
    .map(Into::into)
    .map_err(|e| Error::Script(format!("load DLL {}: {e}", path.display())))
}

pub fn invoke_dll(
    dll: &Path,
    invocation: &DllInvocation,
    context: NativeContext,
) -> Result<DllResult> {
    context.check()?;
    invocation.validate()?;
    if matches!(invocation, DllInvocation::Cer) && context.script.is_none() {
        return Err(invalid("CER DLL execution requires an attached process"));
    }
    let library = load_dll(dll)?;
    context.check()?;
    invoke_library(&library, invocation, context)
}

pub(crate) fn invoke_library(
    library: &libloading::Library,
    invocation: &DllInvocation,
    context: NativeContext,
) -> Result<DllResult> {
    let result = invoke_library_owned(library, invocation, context.clone())?;
    // Synchronous calls retain the phase 4 cooperative cancellation behavior.
    context.check()?;
    Ok(result)
}

/// A target-resident worker returns the actual result of an entry that finished,
/// even if observation timed out while an ordinary C export was running.
pub(crate) fn invoke_library_owned(
    library: &libloading::Library,
    invocation: &DllInvocation,
    context: NativeContext,
) -> Result<DllResult> {
    context.check()?;
    invocation.validate()?;
    let result = match invocation {
        DllInvocation::Cer => DllResult::Cer {
            return_code: crate::abi::run_cer(
                library,
                context
                    .script
                    .clone()
                    .ok_or_else(|| invalid("CER invocation requires a target"))?,
            )?,
        },
        DllInvocation::Export { entry, spec } => {
            DllResult::Export(crate::exports::call_export(library, entry, spec)?)
        }
    };
    Ok(result)
}

pub fn execute_dll(
    host: &Path,
    dll: &Path,
    invocation: DllInvocation,
    context: NativeContext,
    mode: DllMode,
    timeout: Duration,
) -> Result<DllReport> {
    execution_registry().execute_once(host, dll, invocation, context, mode, timeout)
}

/// Compatibility entry points retain unfinished injected calls here so callers can
/// list, wait, cancel during shutdown, and unload instead of losing their handles.
pub fn execution_registry() -> crate::DllRegistry {
    static REGISTRY: std::sync::OnceLock<crate::DllRegistry> = std::sync::OnceLock::new();
    REGISTRY.get_or_init(crate::DllRegistry::default).clone()
}

pub(crate) fn with_timeout<T>(
    cancel: Cancellation,
    timeout: Duration,
    call: impl FnOnce() -> Result<T>,
) -> Result<T> {
    // Timer only records cancellation. The caller still owns all DLL/argument resources.
    let (finished, receiver) = std::sync::mpsc::channel::<()>();
    std::thread::scope(|scope| {
        scope.spawn(move || {
            if receiver.recv_timeout(timeout) == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
                cancel.cancel();
            }
        });
        let result = call();
        drop(finished);
        result
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    #[test]
    fn pe_validation_rejects_damage_executables_and_x86_without_loading() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("中文 with spaces.dll");
        let mut pe = vec![0u8; 256];
        pe[..2].copy_from_slice(b"MZ");
        pe[60..64].copy_from_slice(&64u32.to_le_bytes());
        pe[64..68].copy_from_slice(b"PE\0\0");
        pe[68..70].copy_from_slice(&0x8664u16.to_le_bytes());
        pe[84..86].copy_from_slice(&112u16.to_le_bytes());
        pe[86..88].copy_from_slice(&0x2000u16.to_le_bytes());
        pe[88..90].copy_from_slice(&0x20bu16.to_le_bytes());
        std::fs::write(&path, &pe).unwrap();
        assert!(validate_dll(&path).unwrap().is_absolute());
        for (offset, bytes) in [
            (0, vec![0, 0]),
            (60, u32::MAX.to_le_bytes().to_vec()),
            (68, 0x14cu16.to_le_bytes().to_vec()),
            (86, vec![0, 0]),
            (88, 0x10bu16.to_le_bytes().to_vec()),
        ] {
            let mut bad = pe.clone();
            bad[offset..offset + bytes.len()].copy_from_slice(&bytes);
            std::fs::write(&path, bad).unwrap();
            assert!(validate_dll(&path).is_err());
        }
        std::fs::write(&path, &pe[..90]).unwrap();
        assert!(validate_dll(&path).is_err());
    }
    #[test]
    fn cancellation_does_not_return_while_call_owns_resources() {
        let cancel = Cancellation::default();
        let began = Instant::now();
        let result = with_timeout(cancel.clone(), Duration::from_millis(5), || {
            std::thread::sleep(Duration::from_millis(35));
            cancel.check()
        });
        assert!(matches!(result, Err(Error::Cancelled)));
        assert!(began.elapsed() >= Duration::from_millis(35));
    }
}
