use crate::remote::{Handle, Remote};
use ce_core::{ProcessIdentity, ProcessSession, Result, invalid};
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

#[derive(Serialize, Deserialize)]
pub struct InjectedBootstrap {
    pub version: u32,
    pub pipe: String,
    pub token: String,
    pub controller: u32,
    pub target: ProcessIdentity,
    pub module: u64,
}
#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Loading,
    Service,
    Unloading,
    ReleaseOnly,
}
struct State {
    remote: Remote,
    thread: Option<Handle>,
    pid: u32,
    host: PathBuf,
    module: Option<u64>,
    phase: Phase,
    error: Option<String>,
}
pub(crate) struct InjectedOwner(Option<State>);
impl InjectedOwner {
    pub fn pid(&self) -> u32 {
        self.0.as_ref().unwrap().pid
    }
    pub fn startup_error(&self) -> Option<&str> {
        self.0.as_ref().unwrap().error.as_deref()
    }
    pub fn finished(&mut self) -> Result<bool> {
        self.0.as_mut().unwrap().finished()
    }
    pub fn launch(
        identity: ProcessIdentity,
        host: &Path,
        pipe: &str,
        token: &str,
        timeout: Duration,
    ) -> Result<Self> {
        let host = crate::validate_dll(host)?;
        let remote = Remote::open(identity.pid)?;
        if ProcessIdentity::of(&ProcessSession::open(identity.pid)?)? != identity {
            return Err(invalid("target creation identity changed"));
        }
        let mut state = State {
            remote,
            thread: None,
            pid: identity.pid,
            host,
            module: None,
            phase: Phase::ReleaseOnly,
            error: None,
        };
        if let Err(e) = state.initialize(identity, pipe, token, timeout) {
            state.error = Some(e.to_string());
        }
        // Initialization failures retain a queryable owner until loader threads,
        // library references and bootstrap buffers have all been reclaimed.
        Ok(Self(Some(state)))
    }
}
impl State {
    fn initialize(
        &mut self,
        identity: ProcessIdentity,
        pipe: &str,
        token: &str,
        timeout: Duration,
    ) -> Result<()> {
        use std::os::windows::ffi::OsStrExt;
        let load = self.remote.resolve("kernel32.dll", "LoadLibraryW")?;
        let path: Vec<u8> = self
            .host
            .as_os_str()
            .encode_wide()
            .chain(Some(0))
            .flat_map(u16::to_le_bytes)
            .collect();
        let address = self.remote.allocate(&path)?;
        self.thread = Some(self.remote.begin_thread(load, address)?);
        self.phase = Phase::Loading;
        let start = Instant::now();
        while !self.remote.completed(self.thread.as_ref().unwrap())? {
            if !self.remote.alive() {
                return Err(ce_core::Error::ProcessExited);
            }
            if start.elapsed() >= timeout {
                return Err(invalid(
                    "injected loader timed out; its module and buffers remain owned until completion",
                ));
            }
            thread::sleep(Duration::from_millis(5));
        }
        self.finish_loader()?;
        let module = self
            .module
            .ok_or_else(|| invalid("injected host was not loaded"))?;
        self.remote.release()?;
        let entry = self.remote.resolve_at(module, "cer_injected_start")?;
        let bootstrap = InjectedBootstrap {
            version: crate::SESSION_PROTOCOL_VERSION,
            pipe: pipe.into(),
            token: token.into(),
            controller: std::process::id(),
            target: identity,
            module,
        };
        let bytes = serde_json::to_vec(&bootstrap).map_err(|e| invalid(e.to_string()))?;
        if bytes.len() > 65536 {
            return Err(invalid("injected bootstrap exceeds 64 KiB"));
        }
        let mut block = (bytes.len() as u32).to_le_bytes().to_vec();
        block.extend(bytes);
        let address = self.remote.allocate(&block)?;
        self.thread = Some(self.remote.begin_thread(entry, address)?);
        self.remote.transfer_allocation(address);
        self.phase = Phase::Service;
        Ok(())
    }
    fn finish_loader(&mut self) -> Result<()> {
        let code = self.remote.exit_code(self.thread.as_ref().unwrap())?;
        let module = self
            .remote
            .modules()?
            .into_iter()
            .find(|m| same_path(&m.path, &self.host));
        if code == 0 {
            // Thread results truncate HMODULE to DWORD. Never decrement a possibly
            // preexisting reference when the loader result is ambiguous.
            if module.is_some_and(|m| m.base as u32 == 0) {
                return Err(invalid(
                    "ambiguous zero loader result; retain ownership until target exit",
                ));
            }
            self.thread.take();
            self.phase = Phase::ReleaseOnly;
            return Err(invalid("LoadLibraryW failed in target"));
        }
        self.module = Some(
            module
                .ok_or_else(|| invalid("loaded host missing from target module enumeration"))?
                .base,
        );
        self.thread.take();
        self.phase = Phase::ReleaseOnly;
        Ok(())
    }
    fn finished(&mut self) -> Result<bool> {
        if !self.remote.alive() {
            return Ok(true);
        }
        match self.phase {
            Phase::Service => return self.remote.completed(self.thread.as_ref().unwrap()),
            Phase::Loading => {
                if !self.remote.completed(self.thread.as_ref().unwrap())? {
                    return Ok(false);
                }
                if let Err(e) = self.finish_loader()
                    && self.phase == Phase::Loading
                {
                    return Err(e);
                }
            }
            Phase::Unloading => {
                if !self.remote.completed(self.thread.as_ref().unwrap())? {
                    return Ok(false);
                }
                if self.remote.exit_code(self.thread.as_ref().unwrap())? == 0 {
                    self.phase = Phase::ReleaseOnly;
                    self.thread.take();
                    return Err(invalid("FreeLibrary failed during bootstrap cleanup"));
                }
                self.thread.take();
                self.module = None;
                self.phase = Phase::ReleaseOnly;
            }
            Phase::ReleaseOnly => (),
        }
        if let Some(module) = self.module {
            let free = self.remote.resolve("kernel32.dll", "FreeLibrary")?;
            self.thread = Some(self.remote.begin_thread(free, module)?);
            self.phase = Phase::Unloading;
            return Ok(false);
        }
        self.remote.release()?;
        Ok(true)
    }
}
fn same_path(a: &Path, b: &Path) -> bool {
    a.to_string_lossy()
        .trim_start_matches(r"\\?\")
        .eq_ignore_ascii_case(b.to_string_lossy().trim_start_matches(r"\\?\"))
}
impl Drop for InjectedOwner {
    fn drop(&mut self) {
        if let Some(mut state) = self.0.take()
            && state.phase != Phase::Service
        {
            // Explicit registries retain failed owners. A dropped API client still
            // attempts conservative bootstrap cleanup while the controller lives.
            thread::spawn(move || {
                while !state.finished().unwrap_or(false) {
                    thread::sleep(Duration::from_millis(100));
                }
            });
        }
    }
}
