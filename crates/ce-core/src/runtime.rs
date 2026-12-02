use crate::{AddressExpr, CheatTable, Error, MemoryAccess, Result, Symbols, invalid, write_exact};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

#[derive(Clone, Default)]
pub struct Cancellation(Arc<AtomicBool>, Option<Arc<Cancellation>>);
thread_local! {
    static CANCELLATION_OVERRIDES: std::cell::RefCell<Vec<(usize, Cancellation)>> = const { std::cell::RefCell::new(Vec::new()) };
}
impl Cancellation {
    /// Run cleanup against an independent token on this thread, without resetting or
    /// changing cancellation observed by concurrent jobs or their child tokens.
    pub fn with_override<T>(&self, token: &Cancellation, action: impl FnOnce() -> T) -> T {
        struct Restore;
        impl Drop for Restore {
            fn drop(&mut self) {
                CANCELLATION_OVERRIDES.with(|stack| {
                    stack.borrow_mut().pop();
                });
            }
        }
        let key = Arc::as_ptr(&self.0) as usize;
        assert_ne!(
            key,
            Arc::as_ptr(&token.0) as usize,
            "cleanup token must be independent"
        );
        CANCELLATION_OVERRIDES.with(|stack| stack.borrow_mut().push((key, token.clone())));
        let _restore = Restore;
        action()
    }
    pub fn child(&self) -> Self {
        Self(Arc::default(), Some(Arc::new(self.clone())))
    }
    pub fn reset(&self) {
        self.0.store(false, Ordering::Release);
    }
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }
    pub fn is_cancelled(&self) -> bool {
        let replacement = CANCELLATION_OVERRIDES.with(|stack| {
            stack
                .borrow()
                .iter()
                .rev()
                .find(|(key, _)| *key == Arc::as_ptr(&self.0) as usize)
                .map(|(_, token)| token.clone())
        });
        if let Some(token) = replacement {
            return token.is_cancelled();
        }
        self.0.load(Ordering::Acquire)
            || self.1.as_ref().is_some_and(|parent| parent.is_cancelled())
    }
    pub fn check(&self) -> Result<()> {
        if self.is_cancelled() {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    }
}

struct FreezeTask {
    address: AddressExpr,
    bytes: Vec<u8>,
    interval: Duration,
    next: Instant,
    error: Option<String>,
}
#[derive(Serialize)]
pub struct FreezeStatus {
    pub id: u32,
    pub active: bool,
    pub error: Option<String>,
}
type FreezeTasks = Arc<(Mutex<BTreeMap<u32, FreezeTask>>, Condvar)>;
pub struct FreezeService {
    tasks: FreezeTasks,
    stop: Cancellation,
    thread: Mutex<Option<JoinHandle<()>>>,
}
impl FreezeService {
    pub fn new(memory: Arc<dyn MemoryAccess>, symbols: Symbols) -> Self {
        let tasks: FreezeTasks = Arc::default();
        let stop = Cancellation::default();
        let worker_tasks = tasks.clone();
        let worker_stop = stop.clone();
        let thread = std::thread::spawn(move || {
            let (lock, wake) = &*worker_tasks;
            let mut tasks = lock.lock().expect("freeze tasks lock");
            while !worker_stop.is_cancelled() {
                if !memory.is_alive() {
                    for task in tasks.values_mut() {
                        task.error = Some("target process has exited".into());
                    }
                    worker_stop.cancel();
                    break;
                }
                let now = Instant::now();
                for task in tasks
                    .values_mut()
                    .filter(|t| t.error.is_none() && t.next <= now)
                {
                    if let Err(error) = task
                        .address
                        .resolve(&*memory, &symbols)
                        .and_then(|address| write_exact(&*memory, address, &task.bytes, false))
                    {
                        task.error = Some(error.to_string());
                    }
                    task.next = now + task.interval;
                }
                let wait = tasks
                    .values()
                    .filter(|t| t.error.is_none())
                    .map(|t| t.next.saturating_duration_since(Instant::now()))
                    .min()
                    .unwrap_or(Duration::from_millis(100))
                    .min(Duration::from_millis(100));
                tasks = wake.wait_timeout(tasks, wait).expect("freeze wait").0;
            }
        });
        Self {
            tasks,
            stop,
            thread: Mutex::new(Some(thread)),
        }
    }
    pub fn set(
        &self,
        id: u32,
        address: AddressExpr,
        bytes: Vec<u8>,
        interval: Duration,
    ) -> Result<()> {
        if interval.is_zero() || bytes.is_empty() {
            return Err(invalid(
                "freeze needs nonempty bytes and a positive interval",
            ));
        }
        if self.stop.is_cancelled() {
            return Err(invalid("freeze service is stopped"));
        }
        self.tasks
            .0
            .lock()
            .map_err(|_| invalid("freeze lock poisoned"))?
            .insert(
                id,
                FreezeTask {
                    address,
                    bytes,
                    interval,
                    next: Instant::now(),
                    error: None,
                },
            );
        self.tasks.1.notify_all();
        Ok(())
    }
    pub fn remove(&self, id: u32) {
        if let Ok(mut tasks) = self.tasks.0.lock() {
            tasks.remove(&id);
        }
        self.tasks.1.notify_all();
    }
    fn write_value(
        &self,
        id: u32,
        memory: &dyn MemoryAccess,
        address: u64,
        bytes: &[u8],
        verify: bool,
    ) -> Result<usize> {
        // Exclude scheduler writes while updating both the target and the stored frozen value.
        let mut tasks = self
            .tasks
            .0
            .lock()
            .map_err(|_| invalid("freeze lock poisoned"))?;
        let task = tasks.get_mut(&id).filter(|task| task.error.is_none());
        if task
            .as_ref()
            .is_some_and(|task| bytes.len() > task.bytes.len())
        {
            return Err(invalid("value exceeds frozen record length"));
        }
        let written = write_exact(memory, address, bytes, verify)?;
        if let Some(task) = task {
            task.bytes[..bytes.len()].copy_from_slice(bytes);
        }
        Ok(written)
    }
    pub fn statuses(&self) -> Vec<FreezeStatus> {
        self.tasks
            .0
            .lock()
            .expect("freeze tasks lock")
            .iter()
            .map(|(id, t)| FreezeStatus {
                id: *id,
                active: t.error.is_none(),
                error: t.error.clone(),
            })
            .collect()
    }
    pub fn active(&self, id: u32) -> bool {
        self.tasks
            .0
            .lock()
            .expect("freeze tasks lock")
            .get(&id)
            .is_some_and(|t| t.error.is_none())
    }
    pub fn shutdown(&self) {
        self.stop.cancel();
        self.tasks.1.notify_all();
        if let Some(thread) = self.thread.lock().expect("freeze thread lock").take() {
            let _ = thread.join();
        }
        self.tasks.0.lock().expect("freeze tasks lock").clear();
    }
}
impl Drop for FreezeService {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[derive(Clone)]
pub struct ScriptContext {
    pub memory: Arc<dyn MemoryAccess>,
    pub symbols: Symbols,
    pub table: Arc<Mutex<CheatTable>>,
    pub freezes: Arc<FreezeService>,
    pub cancel: Cancellation,
    pub logs: Arc<Mutex<Vec<String>>>,
    pub active_scripts: Arc<Mutex<BTreeSet<u32>>>,
}
impl ScriptContext {
    pub fn check(&self) -> Result<()> {
        self.cancel.check()?;
        if !self.memory.is_alive() {
            return Err(Error::ProcessExited);
        }
        Ok(())
    }
    pub fn remove_record(&self, id: u32) -> Result<()> {
        let mut table = self.table.lock().map_err(|_| invalid("table lock"))?;
        let records = table.records()?;
        let mut removed = BTreeSet::from([id]);
        loop {
            let before = removed.len();
            for record in &records {
                if record
                    .parent
                    .is_some_and(|parent| removed.contains(&parent))
                {
                    removed.insert(record.id);
                }
            }
            if removed.len() == before {
                break;
            }
        }
        if self
            .active_scripts
            .lock()
            .map_err(|_| invalid("script state lock"))?
            .iter()
            .any(|id| removed.contains(id))
        {
            return Err(invalid(
                "disable active scripts through the session coordinator before removing records",
            ));
        }
        table.remove(id)?;
        for id in removed {
            self.freezes.remove(id);
            self.active_scripts
                .lock()
                .map_err(|_| invalid("script state lock"))?
                .remove(&id);
        }
        Ok(())
    }
    pub fn new(memory: Arc<dyn MemoryAccess>) -> Self {
        let symbols = Symbols::default();
        let freezes = Arc::new(FreezeService::new(memory.clone(), symbols.clone()));
        Self {
            memory,
            symbols,
            freezes,
            table: Arc::new(Mutex::new(CheatTable::default())),
            cancel: Cancellation::default(),
            logs: Arc::default(),
            active_scripts: Arc::default(),
        }
    }
    pub fn for_job(&self) -> Self {
        Self {
            cancel: Cancellation::default(),
            logs: Arc::default(),
            ..self.clone()
        }
    }
    pub fn log(&self, text: impl Into<String>) {
        let mut logs = self.logs.lock().expect("script log lock");
        if logs.len() < 10000 {
            logs.push(text.into());
        }
    }
    pub fn resolve(&self, text: &str) -> Result<u64> {
        AddressExpr::new(text).resolve(&*self.memory, &self.symbols)
    }
    pub fn write_record(&self, id: u32, value: &str, verify: bool) -> Result<usize> {
        let record = self
            .table
            .lock()
            .map_err(|_| invalid("table lock poisoned"))?
            .record(id)?;
        record.ensure_supported()?;
        let ty = record
            .value_type
            .ok_or_else(|| invalid("entry is not a supported value"))?;
        let bytes = ty.encode(value)?;
        if ty.width().is_none() && bytes.len() > record.length {
            return Err(invalid("value exceeds record length"));
        }
        let address = record.address.resolve(&*self.memory, &self.symbols)?;
        self.freezes
            .write_value(id, &*self.memory, address, &bytes, verify)
    }
    pub fn set_active(&self, id: u32, active: bool) -> Result<()> {
        if !active {
            self.freezes.remove(id);
            return Ok(());
        }
        let record = self
            .table
            .lock()
            .map_err(|_| invalid("table lock poisoned"))?
            .record(id)?;
        record.ensure_supported()?;
        let ty = record
            .value_type
            .ok_or_else(|| invalid("entry is not a supported value"))?;
        let width = ty.width().unwrap_or(record.length);
        if width == 0 || width > 16 * 1024 * 1024 {
            return Err(invalid("invalid table value length"));
        }
        let address = record.address.resolve(&*self.memory, &self.symbols)?;
        let mut data = vec![0; width];
        crate::read_exact(&*self.memory, address, &mut data)?;
        self.freezes
            .set(id, record.address, data, Duration::from_millis(100))
    }
}
pub trait ScriptRuntime {
    fn execute(&mut self, source: &str, name: &str) -> Result<()>;
}

pub fn monotonic_millis() -> u64 {
    #[cfg(windows)]
    {
        unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() }
    }
    #[cfg(not(windows))]
    {
        static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        START.get_or_init(Instant::now).elapsed().as_millis() as u64
    }
}
