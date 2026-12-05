use crate::{
    DllInvocation, DllMode, DllResult, NativeContext,
    channel::{Channel, Listener, nonce},
    injected::InjectedOwner,
    service::{Command, ContextWire, Event, Request, Response, SESSION_PROTOCOL_VERSION},
};
use ce_core::{ProcessIdentity, Result, invalid};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::{Child, Command as ProcessCommand, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
static NEXT_MODULE: AtomicU64 = AtomicU64::new(1);
struct CapturedOutput {
    directory: tempfile::TempDir,
    streams: [File; 2],
}
impl CapturedOutput {
    fn new() -> Result<Self> {
        let directory = tempfile::tempdir()?;
        for name in ["stdout", "stderr"] {
            File::create(directory.path().join(name))?;
        }
        let streams = [
            File::open(directory.path().join("stdout"))?,
            File::open(directory.path().join("stderr"))?,
        ];
        Ok(Self { directory, streams })
    }
    fn writer(&self, name: &str) -> Result<File> {
        Ok(File::options()
            .append(true)
            .open(self.directory.path().join(name))?)
    }
    fn collect(&mut self, context: &NativeContext) -> Result<()> {
        for (label, stream) in ["stdout", "stderr"].into_iter().zip(&mut self.streams) {
            let mut bytes = Vec::new();
            (&mut *stream).take(65537).read_to_end(&mut bytes)?;
            if bytes.is_empty() {
                continue;
            }
            let truncated = bytes.len() > 65536;
            if truncated {
                bytes.truncate(65536);
                stream.seek(SeekFrom::End(0))?;
            }
            context.log(format!(
                "{label}: {}{}",
                String::from_utf8_lossy(&bytes),
                if truncated {
                    "\n[truncated at 64 KiB]"
                } else {
                    ""
                }
            ))?;
        }
        Ok(())
    }
}
#[derive(Clone, Debug, Serialize)]
pub struct DllModuleInfo {
    pub id: u64,
    pub path: PathBuf,
    pub mode: DllMode,
    pub target: Option<ProcessIdentity>,
    pub state: String,
    pub pending_request: Option<u64>,
    pub error: Option<String>,
    pub host_pid: u32,
    pub result_available: bool,
}
enum Owner {
    Isolated(Child),
    Injected(InjectedOwner),
}
impl Owner {
    fn pid(&self) -> u32 {
        match self {
            Self::Isolated(c) => c.id(),
            Self::Injected(c) => c.pid(),
        }
    }
    fn finished(&mut self) -> Result<bool> {
        match self {
            Self::Isolated(c) => Ok(c.try_wait()?.is_some()),
            Self::Injected(c) => c.finished(),
        }
    }
    fn kill(&mut self) {
        if let Self::Isolated(c) = self {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}
impl Drop for Owner {
    fn drop(&mut self) {
        self.kill();
    }
}
#[derive(Clone, Copy)]
enum Operation {
    Load,
    Invoke,
    Unload,
}
struct Client {
    channel: Option<Channel>,
    owner: Owner,
    token: String,
    next: u64,
    pending: Option<u64>,
    operation: Option<Operation>,
    loaded: bool,
    cancel_sent: bool,
    context: NativeContext,
    broken: bool,
    startup_error: Option<String>,
    completion: Option<std::result::Result<Option<DllResult>, String>>,
    output: Option<CapturedOutput>,
}
impl Client {
    fn launch(
        host: &Path,
        mode: DllMode,
        target: Option<ProcessIdentity>,
        timeout: Duration,
    ) -> Result<Self> {
        let token = nonce()?;
        let listener = Listener::new(&token)?;
        let output = (mode == DllMode::Isolated)
            .then(CapturedOutput::new)
            .transpose()?;
        let mut owner = match mode {
            DllMode::Isolated => Owner::Isolated(
                ProcessCommand::new(host)
                    .args([
                        "--service",
                        &listener.name,
                        &token,
                        &std::process::id().to_string(),
                    ])
                    .stdin(Stdio::null())
                    .stdout(output.as_ref().unwrap().writer("stdout")?)
                    .stderr(output.as_ref().unwrap().writer("stderr")?)
                    .spawn()?,
            ),
            DllMode::Injected => Owner::Injected(InjectedOwner::launch(
                target.ok_or_else(|| invalid("injected mode requires an attached target"))?,
                &host.with_file_name("cer_injected_host.dll"),
                &listener.name,
                &token,
                timeout,
            )?),
            DllMode::Inproc => unreachable!(),
        };
        let connected = (|| {
            if let Owner::Injected(injected) = &owner
                && let Some(error) = injected.startup_error()
            {
                return Err(invalid(error));
            }
            let mut channel = listener.accept(owner.pid(), timeout)?;
            let began = Instant::now();
            loop {
                if let Some(Response {
                    version,
                    id: 0,
                    event:
                        Event::Hello {
                            token: received,
                            identity,
                        },
                }) = channel.poll::<Response>()?
                {
                    if version != SESSION_PROTOCOL_VERSION
                        || received != token
                        || identity.pid != owner.pid()
                        || (mode == DllMode::Injected && Some(identity) != target)
                    {
                        return Err(invalid("host handshake mismatch"));
                    }
                    break;
                }
                if began.elapsed() >= timeout || owner.finished()? {
                    return Err(invalid("host handshake timed out or host exited"));
                }
                thread::sleep(Duration::from_millis(5));
            }
            Ok(channel)
        })();
        let (channel, startup_error) = match connected {
            Ok(c) => (Some(c), None),
            Err(e) => {
                owner.kill();
                (None, Some(e.to_string()))
            }
        };
        let broken = startup_error.is_some();
        Ok(Self {
            channel,
            owner,
            token,
            next: 1,
            pending: None,
            operation: None,
            loaded: false,
            cancel_sent: false,
            context: NativeContext::default(),
            broken,
            startup_error,
            completion: None,
            output,
        })
    }
    fn send(&mut self, command: Command) -> Result<u64> {
        let id = self.next;
        self.next = self
            .next
            .checked_add(1)
            .ok_or_else(|| invalid("request ID exhausted"))?;
        self.channel
            .as_ref()
            .ok_or_else(|| invalid("host closed"))?
            .send(&Request {
                version: SESSION_PROTOCOL_VERSION,
                token: self.token.clone(),
                id,
                command,
            })?;
        Ok(id)
    }
    fn begin(&mut self, command: Command, context: NativeContext) -> Result<()> {
        if self.broken || self.pending.is_some() {
            return Err(invalid("module is busy or failed"));
        }
        self.completion = None;
        self.operation = Some(match &command {
            Command::Load { .. } => Operation::Load,
            Command::Unload => Operation::Unload,
            _ => Operation::Invoke,
        });
        match self.send(command) {
            Ok(id) => self.pending = Some(id),
            Err(e) => {
                self.broken = true;
                self.channel.take();
                self.owner.kill();
                return Err(e);
            }
        }
        self.context = context;
        self.cancel_sent = false;
        Ok(())
    }
    fn wait(&mut self, timeout: Duration) -> Result<Option<DllResult>> {
        if let Some(result) = self.completion.take() {
            return result.map_err(ce_core::Error::Script);
        }
        let request = self
            .pending
            .ok_or_else(|| invalid("module has no pending request"))?;
        let began = Instant::now();
        loop {
            if matches!(self.owner, Owner::Isolated(_))
                && let Err(error) = self.context.check()
            {
                return Err(self.fail(error));
            }
            self.refresh()?;
            if let Some(result) = self.completion.take() {
                if matches!(self.owner, Owner::Isolated(_)) {
                    self.context.check()?;
                }
                return result.map_err(ce_core::Error::Script);
            }
            let timed_out = began.elapsed() >= timeout;
            if timed_out || (!self.cancel_sent && self.context.cancel.is_cancelled()) {
                if matches!(self.owner, Owner::Isolated(_)) {
                    // Cancellation may arrive after the check at the top of the loop.
                    // Preserve its type for CLI stop, even if the deadline also elapsed.
                    let error = self
                        .context
                        .check()
                        .err()
                        .unwrap_or_else(|| invalid("isolated host timed out and was reaped"));
                    return Err(self.fail(error));
                }
                if !self.cancel_sent {
                    self.send(Command::Cancel { request })?;
                    self.cancel_sent = true;
                }
                return Err(invalid(format!(
                    "injected request {request} is still pending; cancellation requested; use dll wait"
                )));
            }
            thread::sleep(Duration::from_millis(5));
        }
    }
    fn refresh(&mut self) -> Result<()> {
        self.collect_output()?;
        if self.broken {
            return Err(invalid("native host connection failed"));
        }
        for _ in 0..64 {
            let Some(request) = self.pending else {
                break;
            };
            let poll = self
                .channel
                .as_mut()
                .ok_or_else(|| invalid("host closed"))?
                .poll::<Response>();
            match poll {
                Ok(Some(response)) => {
                    if response.version != SESSION_PROTOCOL_VERSION {
                        return Err(self.fail(invalid("host protocol version mismatch")));
                    }
                    if response.id != request {
                        return Err(self.fail(invalid("unexpected host response ID")));
                    }
                    match response.event {
                        Event::Logs { lines } => {
                            for line in lines {
                                self.context.log(line)?;
                            }
                        }
                        Event::Done { result, error } => {
                            self.collect_output()?;
                            self.pending = None;
                            if error.is_none() {
                                match self.operation.take() {
                                    Some(Operation::Load) => self.loaded = true,
                                    Some(Operation::Unload) => self.loaded = false,
                                    _ => (),
                                }
                            }
                            self.completion = Some(match error {
                                Some(e) => Err(e),
                                None => Ok(result),
                            });
                            return Ok(());
                        }
                        _ => {
                            return Err(self.fail(invalid("unexpected host event")));
                        }
                    }
                }
                Err(e) => {
                    return Err(self.fail(ce_core::Error::Script(format!(
                        "native host disconnected or crashed: {e}"
                    ))));
                }
                Ok(None) => break,
            }
        }
        if self.owner.finished()? {
            return Err(self.fail(invalid("native host exited or target crashed")));
        }
        Ok(())
    }
    fn fail(&mut self, error: ce_core::Error) -> ce_core::Error {
        self.broken = true;
        if matches!(self.owner, Owner::Isolated(_)) {
            self.owner.kill();
            self.pending = None;
            let _ = self.collect_output();
        }
        error
    }
    fn collect_output(&mut self) -> Result<()> {
        if let Some(output) = &mut self.output {
            output.collect(&self.context)?;
        }
        Ok(())
    }
    fn close(&mut self, timeout: Duration) -> Result<()> {
        if self.pending.is_some() {
            return Err(invalid(
                "module is busy; wait for its invocation before unloading",
            ));
        }
        if !self.broken {
            self.send(Command::Close)?;
        }
        let start = Instant::now();
        while !self.owner.finished()? {
            if start.elapsed() >= timeout {
                return Err(invalid("host shutdown remains pending"));
            }
            thread::sleep(Duration::from_millis(10));
        }
        self.channel.take();
        self.collect_output()?;
        Ok(())
    }
}
impl Drop for Client {
    fn drop(&mut self) {
        if !self.broken {
            let _ = self.send(Command::Close);
        }
        self.channel.take();
    }
}
enum Backend {
    Inproc(Option<Arc<libloading::Library>>),
    Remote(Box<Client>),
}
struct Module {
    info: Mutex<DllModuleInfo>,
    backend: Mutex<Backend>,
    busy: AtomicBool,
}
#[derive(Default, Clone)]
pub struct DllRegistry {
    modules: Arc<Mutex<BTreeMap<u64, Arc<Module>>>>,
}
impl DllRegistry {
    fn module(&self, id: u64) -> Result<Arc<Module>> {
        self.modules
            .lock()
            .map_err(|_| invalid("DLL registry lock"))?
            .get(&id)
            .cloned()
            .ok_or_else(|| invalid("unknown DLL module ID"))
    }
    pub fn list(&self) -> Result<Vec<DllModuleInfo>> {
        let modules: Vec<_> = self
            .modules
            .lock()
            .map_err(|_| invalid("DLL registry lock"))?
            .values()
            .cloned()
            .collect();
        modules
            .into_iter()
            .map(|m| {
                if let Ok(mut backend) = m.backend.try_lock()
                    && let Backend::Remote(client) = &mut *backend
                    && !client.broken
                {
                    let was_pending = client.pending.is_some();
                    let result = client.refresh();
                    let result = result.and_then(|()| match &client.completion {
                        Some(Err(error)) => Err(invalid(error)),
                        _ => Ok(()),
                    });
                    if was_pending || result.is_err() {
                        update(&m, &backend, &result);
                    }
                }
                m.info
                    .lock()
                    .map(|i| i.clone())
                    .map_err(|_| invalid("module state lock"))
            })
            .collect()
    }
    pub fn load(
        &self,
        host: &Path,
        path: &Path,
        mode: DllMode,
        context: NativeContext,
        timeout: Duration,
    ) -> Result<DllModuleInfo> {
        if timeout.is_zero() {
            return Err(invalid("timeout must be positive"));
        }
        context.check()?;
        let path = crate::validate_dll(path)?;
        let target = context
            .script
            .as_ref()
            .map(|s| ProcessIdentity::of(&*s.memory))
            .transpose()?;
        if mode == DllMode::Injected
            && context
                .script
                .as_ref()
                .is_none_or(|s| s.memory.pointer_width() != 8)
        {
            return Err(invalid(
                "injected execution requires an attached native x64 target",
            ));
        }
        let backend = match mode {
            DllMode::Inproc => Backend::Inproc(Some(Arc::new(crate::dll::load_dll(&path)?))),
            _ => Backend::Remote(Box::new(Client::launch(host, mode, target, timeout)?)),
        };
        let id = NEXT_MODULE.fetch_add(1, Ordering::Relaxed);
        let info = DllModuleInfo {
            id,
            path: path.clone(),
            mode,
            target,
            state: "loading".into(),
            pending_request: None,
            error: None,
            host_pid: match &backend {
                Backend::Remote(client) => client.owner.pid(),
                _ => std::process::id(),
            },
            result_available: false,
        };
        let module = Arc::new(Module {
            info: Mutex::new(info),
            backend: Mutex::new(backend),
            busy: AtomicBool::new(false),
        });
        self.modules
            .lock()
            .map_err(|_| invalid("DLL registry lock"))?
            .insert(id, module.clone());
        let mut backend = module
            .backend
            .lock()
            .map_err(|_| invalid("DLL backend lock"))?;
        let result = if let Backend::Remote(client) = &mut *backend {
            if let Some(error) = &client.startup_error {
                Err(invalid(error))
            } else {
                client
                    .begin(Command::Load { path }, context)
                    .and_then(|()| client.wait(timeout))
                    .map(|_| ())
            }
        } else {
            Ok(())
        };
        update(&module, &backend, &result);
        if let Err(error) = result {
            drop(backend);
            return match self.unload(id, timeout) {
                Ok(()) => Err(error),
                Err(cleanup) => Err(invalid(format!(
                    "module {id} retained: {error}; cleanup: {cleanup}"
                ))),
            };
        }
        Ok(module
            .info
            .lock()
            .map_err(|_| invalid("module state lock"))?
            .clone())
    }
    pub fn invoke(
        &self,
        id: u64,
        invocation: DllInvocation,
        context: NativeContext,
        timeout: Duration,
    ) -> Result<DllResult> {
        invocation.validate()?;
        context.check()?;
        if timeout.is_zero() {
            return Err(invalid("timeout must be positive"));
        }
        let module = self.module(id)?;
        if module.busy.swap(true, Ordering::AcqRel) {
            return Err(invalid("module is busy"));
        }
        let _busy = Busy(&module.busy);
        let mut backend = module
            .backend
            .lock()
            .map_err(|_| invalid("DLL backend lock"))?;
        {
            let mut info = module
                .info
                .lock()
                .map_err(|_| invalid("module state lock"))?;
            if let Some(expected) = info.target
                && context
                    .script
                    .as_ref()
                    .map(|s| ProcessIdentity::of(&*s.memory))
                    .transpose()?
                    != Some(expected)
            {
                return Err(invalid("module belongs to another target session"));
            }
            info.state = "running".into();
            info.error = None;
        }
        let result = (|| match &mut *backend {
            Backend::Inproc(lib) => {
                crate::dll::with_timeout(context.cancel.clone(), timeout, || {
                    crate::dll::invoke_library(
                        lib.as_ref().ok_or_else(|| invalid("module unloaded"))?,
                        &invocation,
                        context,
                    )
                })
            }
            Backend::Remote(client) => {
                if client.pending.is_some() || client.broken || !client.loaded {
                    return Err(invalid("module is busy, unloaded or failed"));
                }
                let injected = matches!(client.owner, Owner::Injected(_));
                let wire = context
                    .script
                    .as_ref()
                    .map(|s| ContextWire::capture(s, client.owner.pid(), injected))
                    .transpose()?;
                client
                    .begin(
                        Command::Invoke {
                            invocation,
                            context: wire,
                        },
                        context,
                    )
                    .and_then(|()| client.wait(timeout))
                    .and_then(|v| v.ok_or_else(|| invalid("host returned no invocation result")))
            }
        })();
        update(&module, &backend, &result);
        result
    }
    pub fn wait(&self, id: u64, timeout: Duration) -> Result<Option<DllResult>> {
        let module = self.module(id)?;
        if module.busy.swap(true, Ordering::AcqRel) {
            return Err(invalid("module is busy"));
        }
        let _busy = Busy(&module.busy);
        let mut backend = module
            .backend
            .lock()
            .map_err(|_| invalid("DLL backend lock"))?;
        let result = match &mut *backend {
            Backend::Remote(c) => c.wait(timeout),
            _ => Err(invalid("in-process invocation has no detached wait")),
        };
        update(&module, &backend, &result);
        result
    }
    pub fn unload(&self, id: u64, timeout: Duration) -> Result<()> {
        let module = self.module(id)?;
        if module.busy.swap(true, Ordering::AcqRel) {
            return Err(invalid("module is busy"));
        }
        let _busy = Busy(&module.busy);
        let mut backend = module
            .backend
            .lock()
            .map_err(|_| invalid("DLL backend lock"))?;
        let result = match &mut *backend {
            Backend::Inproc(lib) => {
                lib.take();
                Ok(())
            }
            Backend::Remote(c) => {
                if c.broken {
                    c.channel.take();
                    c.owner.kill();
                    if c.owner.finished()? {
                        Ok(())
                    } else {
                        Err(invalid(
                            "disconnected injected host is still running; resources are retained until it exits",
                        ))
                    }
                } else if c.pending.is_some() {
                    Err(invalid("module is busy; use dll wait"))
                } else {
                    c.begin(Command::Unload, NativeContext::default())
                        .and_then(|()| c.wait(timeout))
                        .and_then(|_| c.close(timeout))
                }
            }
        };
        update(&module, &backend, &result);
        result?;
        self.modules
            .lock()
            .map_err(|_| invalid("DLL registry lock"))?
            .remove(&id);
        Ok(())
    }
    pub fn shutdown(&self) -> Result<()> {
        for info in self.list()?.into_iter().rev() {
            if info.pending_request.is_some() && info.state != "failed" {
                // Cleanup has an independent token; request cancellation without killing the target.
                {
                    let module = self.module(info.id)?;
                    let mut backend = module
                        .backend
                        .lock()
                        .map_err(|_| invalid("DLL backend lock"))?;
                    if let Backend::Remote(c) = &mut *backend
                        && let Some(request) = c.pending
                    {
                        c.send(Command::Cancel { request })?;
                        c.cancel_sent = true;
                    }
                }
                let result = self.wait(info.id, Duration::from_secs(30));
                if self
                    .module(info.id)?
                    .info
                    .lock()
                    .map_err(|_| invalid("module state lock"))?
                    .pending_request
                    .is_some()
                {
                    result?;
                }
            }
            self.unload(info.id, Duration::from_secs(30))?;
        }
        Ok(())
    }
    pub fn execute_once(
        &self,
        host: &Path,
        path: &Path,
        invocation: DllInvocation,
        context: NativeContext,
        mode: DllMode,
        timeout: Duration,
    ) -> Result<crate::DllReport> {
        invocation.validate()?;
        context.check()?;
        let began = Instant::now();
        let module = self.load(host, path, mode, context.clone(), timeout)?;
        let result = self.invoke(module.id, invocation, context, timeout);
        let pending = self
            .module(module.id)?
            .info
            .lock()
            .map_err(|_| invalid("module state lock"))?
            .pending_request
            .is_some();
        if pending {
            return Err(invalid(format!(
                "module {} retained: {}",
                module.id,
                result
                    .err()
                    .map(|e| e.to_string())
                    .unwrap_or_else(|| "request pending".into())
            )));
        }
        self.unload(module.id, timeout)?;
        Ok(crate::DllReport {
            dll: module.path,
            mode,
            execution_seconds: began.elapsed().as_secs_f64(),
            invocation: result?,
        })
    }
}
struct Busy<'a>(&'a AtomicBool);
impl Drop for Busy<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}
fn update<T>(module: &Module, backend: &Backend, result: &Result<T>) {
    if let Ok(mut info) = module.info.lock() {
        info.error = result.as_ref().err().map(ToString::to_string);
        info.pending_request = match backend {
            Backend::Remote(c) => c.pending,
            _ => None,
        };
        info.result_available = matches!(backend,Backend::Remote(c) if c.completion.is_some());
        info.state = match backend {
            Backend::Remote(c) if c.broken => "failed",
            Backend::Remote(c) if c.pending.is_some() => match c.operation {
                Some(Operation::Load) => "loading",
                Some(Operation::Unload) => "unloading",
                _ => "running",
            },
            Backend::Remote(c) if !c.loaded => "unloaded",
            Backend::Inproc(None) => "unloaded",
            _ => "loaded",
        }
        .into();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ce_core::{Cancellation, Error, MemoryAccess, MemoryRegion, ModuleInfo, ScriptContext};
    use std::{io::Write, os::windows::process::CommandExt};

    struct CancelDuringCheck {
        cancel: Cancellation,
        armed: AtomicBool,
    }
    impl MemoryAccess for CancelDuringCheck {
        fn pid(&self) -> u32 {
            1
        }
        fn pointer_width(&self) -> usize {
            8
        }
        fn is_alive(&self) -> bool {
            if self.armed.swap(false, Ordering::AcqRel) {
                self.cancel.cancel();
            }
            true
        }
        fn regions(&self) -> Result<Vec<MemoryRegion>> {
            unreachable!()
        }
        fn modules(&self) -> Result<Vec<ModuleInfo>> {
            unreachable!()
        }
        fn read_into(&self, _: u64, _: &mut [u8]) -> Result<usize> {
            unreachable!()
        }
        fn write(&self, _: u64, _: &[u8]) -> Result<usize> {
            unreachable!()
        }
    }

    fn idle_isolated_client(context: NativeContext) -> (Client, Channel) {
        let listener = Listener::new(&nonce().unwrap()).unwrap();
        let name = listener.name.clone();
        let pid = std::process::id();
        let peer = thread::spawn(move || Channel::connect(&name, pid).unwrap());
        let channel = listener.accept(pid, Duration::from_secs(5)).unwrap();
        let peer = peer.join().unwrap();
        // A harmless child waits for stdin while a local pipe models a pending host.
        // No DLL is loaded or injected by these unit tests.
        let owner = Owner::Isolated(
            ProcessCommand::new(std::env::var_os("COMSPEC").unwrap())
                .args(["/d", "/c", "set /p CER_TEST_INPUT="])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW)
                .spawn()
                .unwrap(),
        );
        (
            Client {
                channel: Some(channel),
                owner,
                token: String::new(),
                next: 2,
                pending: Some(1),
                operation: Some(Operation::Invoke),
                loaded: true,
                cancel_sent: false,
                context,
                broken: false,
                startup_error: None,
                completion: None,
                output: Some(CapturedOutput::new().unwrap()),
            },
            peer,
        )
    }

    #[test]
    fn isolated_cancellation_during_context_check_preserves_error_and_reaps_host() {
        let memory = Arc::new(CancelDuringCheck {
            cancel: Cancellation::default(),
            armed: AtomicBool::new(false),
        });
        let mut script = ScriptContext::new(memory.clone());
        script.freezes.shutdown();
        script.cancel = memory.cancel.clone();
        let context = NativeContext::from_script(script);
        let logs = context.logs.clone();
        let (mut client, _peer) = idle_isolated_client(context);
        client
            .output
            .as_ref()
            .unwrap()
            .writer("stdout")
            .unwrap()
            .write_all(b"pending call\n")
            .unwrap();

        // The first check sees an uncancelled token, then is_alive sets it before
        // refresh and the later cancellation branch. No timing or sleeps are needed.
        assert!(!client.context.cancel.is_cancelled());
        memory.armed.store(true, Ordering::Release);
        let error = client.wait(Duration::from_secs(5)).unwrap_err();
        assert!(matches!(error, Error::Cancelled), "{error:?}");
        assert!(client.broken && client.pending.is_none());
        assert!(client.owner.finished().unwrap());
        assert!(!client.cancel_sent);
        assert_eq!(*logs.lock().unwrap(), ["stdout: pending call\n"]);
    }

    #[test]
    fn isolated_deadline_without_cancellation_is_a_timeout_and_reaps_host() {
        let (mut client, _peer) = idle_isolated_client(NativeContext::default());
        let error = client.wait(Duration::ZERO).unwrap_err();
        assert!(!matches!(error, Error::Cancelled), "{error:?}");
        assert!(error.to_string().contains("timed out"), "{error}");
        assert!(client.broken && client.pending.is_none());
        assert!(client.owner.finished().unwrap());
        assert!(!client.context.cancel.is_cancelled());
    }

    #[test]
    fn isolated_output_is_incremental_and_bounded_without_loading_code() {
        let mut output = CapturedOutput::new().unwrap();
        let first = NativeContext::default();
        output
            .writer("stdout")
            .unwrap()
            .write_all(b"first call\n")
            .unwrap();
        output.collect(&first).unwrap();
        output.collect(&first).unwrap();
        assert_eq!(*first.logs.lock().unwrap(), ["stdout: first call\n"]);
        let second = NativeContext::default();
        output
            .writer("stderr")
            .unwrap()
            .write_all(&vec![b'x'; 100000])
            .unwrap();
        output.collect(&second).unwrap();
        output.collect(&second).unwrap();
        let logs = second.logs.lock().unwrap();
        assert_eq!(logs.len(), 1);
        assert!(logs[0].ends_with("[truncated at 64 KiB]"));
        assert!(logs[0].len() < 65600);
    }
}
