use crate::{DllInvocation, DllResult, NativeContext, channel::Channel};
use ce_core::*;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, mpsc},
    thread::{self, JoinHandle},
    time::Duration,
};
pub const SESSION_PROTOCOL_VERSION: u32 = 2;
#[derive(Serialize, Deserialize)]
pub(crate) struct Request {
    pub version: u32,
    pub token: String,
    pub id: u64,
    pub command: Command,
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Command {
    Load {
        path: PathBuf,
    },
    Invoke {
        invocation: DllInvocation,
        context: Option<ContextWire>,
    },
    Cancel {
        request: u64,
    },
    Query,
    Unload,
    Close,
}
#[derive(Serialize, Deserialize)]
pub(crate) struct ContextWire {
    pub identity: ProcessIdentity,
    pub handle: Option<u64>,
    pub symbols: BTreeMap<String, u64>,
    pub table_xml: String,
}
impl ContextWire {
    pub fn capture(context: &ScriptContext, host: u32, injected: bool) -> Result<Self> {
        let identity = ProcessIdentity::of(&*context.memory)?;
        let symbols = context
            .symbols
            .read()
            .map_err(|_| invalid("symbol lock"))?
            .clone();
        let table_xml = context
            .table
            .lock()
            .map_err(|_| invalid("table lock"))?
            .to_xml()?;
        let handle = if injected {
            None
        } else {
            Some(context.memory.duplicate_into(host)?)
        };
        Ok(Self {
            identity,
            handle,
            symbols,
            table_xml,
        })
    }
    fn materialize(self, injected: bool) -> Result<ScriptContext> {
        let memory = if injected {
            if self.handle.is_some() || self.identity.pid != std::process::id() {
                return Err(invalid("injected context identity mismatch"));
            }
            ProcessSession::open(std::process::id())?
        } else {
            // This value is a process handle explicitly duplicated into this authenticated host.
            unsafe {
                ProcessSession::from_owned_handle(
                    self.handle
                        .ok_or_else(|| invalid("missing duplicated target handle"))?,
                )?
            }
        };
        if ProcessIdentity::of(&memory)? != self.identity {
            return Err(invalid("target creation identity mismatch"));
        }
        let context = ScriptContext::new(Arc::new(memory));
        *context
            .symbols
            .write()
            .map_err(|_| invalid("symbol lock"))? = self.symbols;
        *context.table.lock().map_err(|_| invalid("table lock"))? =
            CheatTable::parse(&self.table_xml)?;
        Ok(context)
    }
}
#[derive(Serialize, Deserialize)]
pub(crate) struct Response {
    pub version: u32,
    pub id: u64,
    pub event: Event,
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub(crate) enum Event {
    Hello {
        token: String,
        identity: ProcessIdentity,
    },
    Done {
        result: Option<DllResult>,
        error: Option<String>,
    },
    Logs {
        lines: Vec<String>,
    },
    Status {
        running: Option<u64>,
        loaded: bool,
    },
}
fn send(channel: &Channel, id: u64, event: Event) -> Result<()> {
    channel.send(&Response {
        version: SESSION_PROTOCOL_VERSION,
        id,
        event,
    })
}
enum Completed {
    Loaded(Arc<libloading::Library>),
    Invoked(DllResult),
    Unloaded,
}
struct Work {
    id: u64,
    cancel: Cancellation,
    context: NativeContext,
    log_cursor: usize,
    receiver: mpsc::Receiver<Result<Completed>>,
    thread: Option<JoinHandle<()>>,
}
impl Drop for Work {
    fn drop(&mut self) {
        self.cancel.cancel();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
fn start(
    id: u64,
    context: NativeContext,
    call: impl FnOnce() -> Result<Completed> + Send + 'static,
) -> Work {
    let (tx, receiver) = mpsc::channel();
    let thread = thread::spawn(move || {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(call))
            .unwrap_or_else(|_| Err(invalid("native worker panicked")));
        let _ = tx.send(result);
    });
    Work {
        id,
        cancel: context.cancel.clone(),
        context,
        log_cursor: 0,
        receiver,
        thread: Some(thread),
    }
}
/// Entry used by both the standalone companion and the target-resident DLL.
pub fn service_main(pipe: &str, token: &str, controller: u32, injected: bool) -> Result<()> {
    let mut channel = Channel::connect(pipe, controller)?;
    let identity = ProcessIdentity::of(&ProcessSession::open(std::process::id())?)?;
    send(
        &channel,
        0,
        Event::Hello {
            token: token.into(),
            identity,
        },
    )?;
    let mut library: Option<Arc<libloading::Library>> = None;
    let mut work: Option<Work> = None;
    let mut last_id = 0;
    let mut closing = false;
    let mut connected = true;
    loop {
        if let Some(task) = work.as_mut() {
            let lines = {
                let logs = task.context.logs.lock().map_err(|_| invalid("log lock"))?;
                let lines = logs[task.log_cursor..].to_vec();
                task.log_cursor = logs.len();
                lines
            };
            if connected
                && !lines.is_empty()
                && send(&channel, task.id, Event::Logs { lines }).is_err()
            {
                connected = false;
                closing = true;
                task.cancel.cancel();
            }
            match task.receiver.try_recv() {
                Ok(result) => {
                    let mut task = work.take().unwrap();
                    let _ = task.thread.take().unwrap().join();
                    // Joining establishes that neither code nor argument storage is still in use.
                    let final_logs = task.context.logs.lock().map_err(|_| invalid("log lock"))?
                        [task.log_cursor..]
                        .to_vec();
                    if connected && !final_logs.is_empty() {
                        let _ = send(&channel, task.id, Event::Logs { lines: final_logs });
                    }
                    let (result, error) = match result {
                        Ok(Completed::Loaded(lib)) => {
                            library = Some(lib);
                            (None, None)
                        }
                        Ok(Completed::Invoked(value)) => (Some(value), None),
                        Ok(Completed::Unloaded) => (None, None),
                        Err(e) => (None, Some(e.to_string())),
                    };
                    if connected && send(&channel, task.id, Event::Done { result, error }).is_err()
                    {
                        connected = false;
                        closing = true;
                    }
                }
                Err(mpsc::TryRecvError::Empty) => (),
                Err(mpsc::TryRecvError::Disconnected) => {
                    return Err(invalid("native worker disconnected"));
                }
            }
        }
        if closing && work.is_none() {
            break;
        }
        if !connected {
            thread::sleep(Duration::from_millis(10));
            continue;
        }
        let request = match channel.poll::<Request>() {
            Ok(Some(r)) => r,
            Ok(None) => {
                thread::sleep(Duration::from_millis(5));
                continue;
            }
            Err(_) => {
                connected = false;
                closing = true;
                if let Some(t) = &work {
                    t.cancel.cancel();
                }
                continue;
            }
        };
        if request.version != SESSION_PROTOCOL_VERSION
            || request.token != token
            || request.id <= last_id
        {
            closing = true;
            if let Some(t) = &work {
                t.cancel.cancel();
            }
            continue;
        }
        last_id = request.id;
        let id = request.id;
        match request.command {
            Command::Cancel { request } => {
                if let Some(t) = &work
                    && t.id == request
                {
                    t.cancel.cancel();
                }
            }
            Command::Query => {
                send(
                    &channel,
                    id,
                    Event::Status {
                        running: work.as_ref().map(|t| t.id),
                        loaded: library.is_some(),
                    },
                )?;
            }
            Command::Close => {
                closing = true;
                if let Some(t) = &work {
                    t.cancel.cancel();
                }
            }
            _ if closing || work.is_some() => {
                send(
                    &channel,
                    id,
                    Event::Done {
                        result: None,
                        error: Some("module is busy or closing".into()),
                    },
                )?;
            }
            Command::Load { path } => {
                if library.is_some() {
                    send(
                        &channel,
                        id,
                        Event::Done {
                            result: None,
                            error: Some("module already loaded".into()),
                        },
                    )?;
                    continue;
                }
                work = Some(start(id, NativeContext::default(), move || {
                    Ok(Completed::Loaded(Arc::new(crate::dll::load_dll(&path)?)))
                }));
            }
            Command::Invoke {
                invocation,
                context,
            } => {
                let prepared = (|| -> Result<_> {
                    invocation.validate()?;
                    let lib = library
                        .clone()
                        .ok_or_else(|| invalid("module is not loaded"))?;
                    let context = match context {
                        Some(c) => NativeContext::from_script(c.materialize(injected)?),
                        None => NativeContext::default(),
                    };
                    if matches!(invocation, DllInvocation::Cer) && context.script.is_none() {
                        return Err(invalid("CER call requires target context"));
                    }
                    Ok((lib, context))
                })();
                match prepared {
                    Ok((lib, context)) => {
                        let captured = context.clone();
                        work = Some(start(id, context, move || {
                            if injected {
                                crate::dll::invoke_library_owned(&lib, &invocation, captured)
                            } else {
                                crate::dll::invoke_library(&lib, &invocation, captured)
                            }
                            .map(Completed::Invoked)
                        }));
                    }
                    Err(e) => send(
                        &channel,
                        id,
                        Event::Done {
                            result: None,
                            error: Some(e.to_string()),
                        },
                    )?,
                }
            }
            Command::Unload => {
                let lib = library.take();
                work = Some(start(id, NativeContext::default(), move || {
                    drop(lib);
                    Ok(Completed::Unloaded)
                }));
            }
        }
    }
    drop(library); // No callback, worker, or user DLL reference survives this point.
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn protocol_keeps_target_handles_out_of_ordinary_calls() {
        let r = Request {
            version: SESSION_PROTOCOL_VERSION,
            token: "t".into(),
            id: 1,
            command: Command::Invoke {
                invocation: DllInvocation::Export {
                    entry: "f".into(),
                    spec: serde_json::from_str(r#"{"version":1,"return_type":"i32","args":[]}"#)
                        .unwrap(),
                },
                context: None,
            },
        };
        let json = serde_json::to_string(&r).unwrap();
        assert!(!json.contains("handle"));
        assert!(serde_json::from_str::<Request>(&json).is_ok());
    }
    #[test]
    fn authenticated_control_query_and_replay_rejection_without_loading_code() {
        use crate::channel::{Listener, nonce};
        let token = nonce().unwrap();
        let listener = Listener::new(&token).unwrap();
        let name = listener.name.clone();
        let copy = token.clone();
        let pid = std::process::id();
        let host = thread::spawn(move || service_main(&name, &copy, pid, false));
        let mut channel = listener.accept(pid, Duration::from_secs(5)).unwrap();
        let receive = |channel: &mut Channel| {
            let start = std::time::Instant::now();
            loop {
                if let Some(response) = channel.poll::<Response>().unwrap() {
                    break response;
                }
                assert!(start.elapsed() < Duration::from_secs(5));
                thread::sleep(Duration::from_millis(1));
            }
        };
        assert!(matches!(receive(&mut channel).event, Event::Hello { .. }));
        channel
            .send(&Request {
                version: SESSION_PROTOCOL_VERSION,
                token: token.clone(),
                id: 1,
                command: Command::Query,
            })
            .unwrap();
        assert!(matches!(
            receive(&mut channel).event,
            Event::Status {
                loaded: false,
                running: None
            }
        ));
        channel
            .send(&Request {
                version: SESSION_PROTOCOL_VERSION,
                token,
                id: 1,
                command: Command::Query,
            })
            .unwrap();
        host.join().unwrap().unwrap();
    }
}
