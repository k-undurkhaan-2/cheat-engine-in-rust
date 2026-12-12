use crate::execution::{ExecutionLog, ExportNamespace};
use crate::{PreparedScript, planner::*, syntax::AaResult};
mod execution;
use ce_core::*;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

static NEXT_ID: AtomicU64 = AtomicU64::new(1);
fn next_id() -> u64 {
    NEXT_ID.fetch_add(1, Ordering::Relaxed)
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ActivationHandle {
    pub session: u64,
    pub id: u64,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ActivationState {
    Enabled,
    RecoveryRequired,
}
#[derive(Clone, Debug, Serialize)]
pub struct PatchInfo {
    pub address: u64,
    pub before: Vec<u8>,
    pub expected: Vec<u8>,
    pub modified: bool,
    pub flush_required: bool,
}
#[derive(Clone, Debug, Serialize)]
pub struct ProtectionInfo {
    pub address: u64,
    pub before: PageProtection,
    pub expected: PageProtection,
    pub persistent: bool,
}
#[derive(Clone, Debug, Serialize)]
pub struct ActivationInfo {
    pub handle: ActivationHandle,
    pub target: ProcessIdentity,
    pub state: ActivationState,
    pub source: String,
    pub error: Option<String>,
    pub allocations: Vec<Allocation>,
    pub patches: Vec<PatchInfo>,
    pub protections: Vec<ProtectionInfo>,
    pub symbols: BTreeMap<String, u64>,
}
#[derive(Clone, Debug, Serialize)]
pub struct GlobalAllocationInfo {
    #[serde(flatten)]
    pub allocation: Allocation,
    pub target: ProcessIdentity,
    pub registered: bool,
    pub state: ActivationState,
    pub error: Option<String>,
}
struct Activation {
    info: ActivationInfo,
    locals: BTreeMap<String, u64>,
    patches_removed: bool,
    new_globals: Vec<Allocation>,
    global_publish: BTreeMap<String, u64>,
    global_remove: BTreeSet<String>,
}

/// One target/session owns all activation handles. Callers serialize lifecycle operations.
/// No Drop implementation writes target memory: cleanup failures must remain observable.
pub struct Engine {
    memory: Arc<dyn MemoryAccess>,
    symbols: Symbols,
    session: u64,
    active: BTreeMap<u64, Activation>,
    retired: BTreeSet<u64>,
    globals: BTreeMap<String, GlobalAllocationInfo>,
    executions: ExecutionLog,
}
impl Engine {
    pub fn new(memory: Arc<dyn MemoryAccess>, symbols: Symbols) -> Self {
        Self::with_executor(memory, symbols, Arc::new(crate::UnsupportedExecutor))
    }
    pub fn with_executor(
        memory: Arc<dyn MemoryAccess>,
        symbols: Symbols,
        executor: Arc<dyn crate::AaExecutor>,
    ) -> Self {
        Self {
            memory,
            symbols,
            session: next_id(),
            active: BTreeMap::new(),
            retired: BTreeSet::new(),
            globals: BTreeMap::new(),
            executions: ExecutionLog::new(executor),
        }
    }
    pub fn list(&self) -> Vec<ActivationInfo> {
        self.active.values().map(|a| a.info.clone()).collect()
    }
    pub fn globals(&self) -> AaResult<Vec<GlobalAllocationInfo>> {
        let symbols = self.symbols.read().map_err(|e| diag(1, e))?;
        let mut result: Vec<_> = self.globals.values().cloned().collect();
        for record in self.active.values() {
            result.extend(
                record
                    .new_globals
                    .iter()
                    .map(|allocation| GlobalAllocationInfo {
                        allocation: allocation.clone(),
                        target: record.info.target,
                        registered: false,
                        state: ActivationState::RecoveryRequired,
                        error: record.info.error.clone(),
                    }),
            );
        }
        for global in &mut result {
            global.registered =
                symbols.get(&global.allocation.name) == Some(&global.allocation.address);
        }
        result.sort_by(|a, b| a.allocation.name.cmp(&b.allocation.name));
        Ok(result)
    }
    /// Release only after every activation/recovery journal has been withdrawn.
    pub fn clear_globals(&mut self) -> AaResult<()> {
        let pending = self.active_executions(false)?;
        if !pending.is_empty() {
            return Err(diag(
                1,
                format!(
                    "native AA operations still own resources; wait for executions {pending:?} before cleanup"
                ),
            ));
        }
        if !self.active.is_empty() {
            return Err(diag(
                1,
                "disable all activations and finish recovery before clearing globals",
            ));
        }
        let alive = self.memory.is_alive();
        let identity = if alive { Some(self.identity()?) } else { None };
        let mut symbols = self.symbols.write().map_err(|e| diag(1, e))?;
        let mut errors = Vec::new();
        self.globals.retain(|name, global| {
            let result = (|| {
                if alive {
                    if identity.as_ref() != Some(&global.target) {
                        return Err(diag(1, "global target identity changed"));
                    }
                    if symbols
                        .get(name)
                        .is_some_and(|a| *a != global.allocation.address)
                    {
                        return Err(diag(1, format!("global symbol {name} changed ownership")));
                    }
                    self.memory
                        .release(global.allocation.address)
                        .map_err(|e| diag(1, e))?;
                }
                if symbols.get(name) == Some(&global.allocation.address) {
                    symbols.remove(name);
                }
                Ok(())
            })();
            match result {
                Ok(()) => false,
                Err(error) => {
                    global.state = ActivationState::RecoveryRequired;
                    global.error = Some(error.to_string());
                    errors.push(error.to_string());
                    true
                }
            }
        });
        if errors.is_empty() {
            Ok(())
        } else {
            Err(diag(1, errors.join("; ")))
        }
    }
    fn global_snapshot(&self) -> AaResult<BTreeMap<String, Allocation>> {
        let identity = self.identity()?;
        if self.active.values().any(|a| !a.new_globals.is_empty()) {
            return Err(diag(1, "finish pending global allocation recovery first"));
        }
        for global in self.globals.values() {
            if global.target != identity {
                return Err(diag(1, "global target identity changed"));
            }
            if global.state == ActivationState::RecoveryRequired {
                return Err(diag(1, "retry global cleanup before activating scripts"));
            }
        }
        Ok(self
            .globals
            .iter()
            .map(|(name, g)| (name.clone(), g.allocation.clone()))
            .collect())
    }
    pub fn source(&self, handle: ActivationHandle) -> AaResult<Option<String>> {
        self.validate_handle(handle)?;
        Ok(self.active.get(&handle.id).map(|a| a.info.source.clone()))
    }
    pub fn handle(&self, id: u64) -> ActivationHandle {
        ActivationHandle {
            session: self.session,
            id,
        }
    }
    fn validate_handle(&self, handle: ActivationHandle) -> AaResult<()> {
        if handle.session != self.session
            || (!self.active.contains_key(&handle.id) && !self.retired.contains(&handle.id))
        {
            Err(diag(1, "activation handle does not belong to this session"))
        } else {
            Ok(())
        }
    }
    fn identity(&self) -> AaResult<ProcessIdentity> {
        if !self.memory.is_alive() {
            return Err(diag(1, Error::ProcessExited));
        }
        ProcessIdentity::of(&*self.memory).map_err(|e| diag(1, e))
    }
    pub fn enable(
        &mut self,
        source: &str,
        expanded: &str,
        cancel: &Cancellation,
    ) -> AaResult<ActivationHandle> {
        self.enable_prepared(source, &PreparedScript::plain(expanded), cancel)
    }
    pub fn enable_prepared(
        &mut self,
        source: &str,
        expanded: &PreparedScript,
        cancel: &Cancellation,
    ) -> AaResult<ActivationHandle> {
        self.start(source, expanded, false, false, cancel)
            .map(|h| h.expect("enable publishes an activation"))
    }
    pub fn check(&mut self, expanded: &str, cancel: &Cancellation) -> AaResult<()> {
        self.check_prepared(&PreparedScript::plain(expanded), cancel)
    }
    pub fn check_prepared(
        &mut self,
        expanded: &PreparedScript,
        cancel: &Cancellation,
    ) -> AaResult<()> {
        self.start(&expanded.text, expanded, true, false, cancel)
            .map(|_| ())
    }
    /// Validate an inactive disable section without permitting resource creation.
    pub fn check_inactive_disable(
        &mut self,
        expanded: &str,
        cancel: &Cancellation,
    ) -> AaResult<()> {
        self.check_inactive_disable_prepared(&PreparedScript::plain(expanded), cancel)
    }
    pub fn check_inactive_disable_prepared(
        &mut self,
        expanded: &PreparedScript,
        cancel: &Cancellation,
    ) -> AaResult<()> {
        self.start(&expanded.text, expanded, true, true, cancel)
            .map(|_| ())
    }
    /// Check the saved disable section with its activation-local symbols and allocations.
    pub fn check_disable(
        &self,
        handle: ActivationHandle,
        expanded: &str,
        cancel: &Cancellation,
    ) -> AaResult<()> {
        self.check_disable_prepared(handle, &PreparedScript::plain(expanded), cancel)
    }
    pub fn check_disable_prepared(
        &self,
        handle: ActivationHandle,
        expanded: &PreparedScript,
        cancel: &Cancellation,
    ) -> AaResult<()> {
        self.validate_handle(handle)?;
        let record = self
            .active
            .get(&handle.id)
            .ok_or_else(|| diag(1, "activation is already disabled"))?;
        let symbols = self.symbols.read().map_err(|e| diag(1, e))?.clone();
        let mut allocations = record.info.allocations.clone();
        let globals = self.global_snapshot()?;
        let mut created = Vec::new();
        prepare(
            &self.memory,
            &symbols,
            expanded,
            &record.locals,
            Resources {
                private: &mut allocations,
                globals: &globals,
                created: &mut created,
                exports: self.export_namespace()?,
            },
            true,
            cancel,
        )
        .map(|_| ())
    }
    fn start(
        &mut self,
        source: &str,
        expanded: &PreparedScript,
        check: bool,
        disabling: bool,
        cancel: &Cancellation,
    ) -> AaResult<Option<ActivationHandle>> {
        let handle = self.reserve(source)?;
        self.finish_reserved(handle, expanded, check, disabling, cancel)
    }
    /// Reserve an activation identity before preprocessing can start native operations.
    pub fn reserve(&mut self, source: &str) -> AaResult<ActivationHandle> {
        let handle = self.handle(next_id());
        let record = Activation {
            info: ActivationInfo {
                handle,
                target: self.identity()?,
                state: ActivationState::RecoveryRequired,
                source: source.into(),
                error: None,
                allocations: Vec::new(),
                patches: Vec::new(),
                protections: Vec::new(),
                symbols: BTreeMap::new(),
            },
            locals: BTreeMap::new(),
            patches_removed: false,
            new_globals: Vec::new(),
            global_publish: BTreeMap::new(),
            global_remove: BTreeSet::new(),
        };
        self.active.insert(handle.id, record);
        Ok(handle)
    }
    pub fn enable_reserved(
        &mut self,
        handle: ActivationHandle,
        expanded: &PreparedScript,
        cancel: &Cancellation,
    ) -> AaResult<ActivationHandle> {
        self.finish_reserved(handle, expanded, false, false, cancel)
            .map(|h| h.expect("enable publishes an activation"))
    }
    pub fn abort_preparation(&mut self, handle: ActivationHandle) -> AaResult<()> {
        self.recover(handle)
    }
    fn finish_reserved(
        &mut self,
        handle: ActivationHandle,
        expanded: &PreparedScript,
        check: bool,
        disabling: bool,
        cancel: &Cancellation,
    ) -> AaResult<Option<ActivationHandle>> {
        self.validate_handle(handle)?;
        let mut record = self
            .active
            .remove(&handle.id)
            .ok_or_else(|| diag(1, "activation is already disabled"))?;
        let result = (|| {
            let symbols = self.symbols.read().map_err(|e| diag(1, e))?.clone();
            let globals = self.global_snapshot()?;
            let plan = prepare(
                &self.memory,
                &symbols,
                expanded,
                &BTreeMap::new(),
                Resources {
                    private: &mut record.info.allocations,
                    globals: &globals,
                    created: &mut record.new_globals,
                    exports: self.export_namespace()?,
                },
                disabling,
                cancel,
            )?;
            self.overlap(&plan)?;
            record.locals = plan.locals;
            if check {
                return Ok(());
            }
            // Hold the symbol publication lock until writes and registration finish.
            let mut published = self.symbols.write().map_err(|e| diag(1, e))?;
            if *published != symbols {
                return Err(diag(1, "symbols changed while preparing activation"));
            }
            for read in &plan.reads {
                read.verify(&*self.memory)?;
            }
            for write in &plan.writes {
                let mut before = vec![0; write.bytes.len()];
                read_exact(&*self.memory, write.address, &mut before)
                    .map_err(|e| diag(write.line, e))?;
                record.info.patches.push(PatchInfo {
                    address: write.address,
                    expected: before.clone(),
                    before,
                    modified: false,
                    flush_required: false,
                });
            }
            capture_pages(&*self.memory, &mut record, &plan.writes, &plan.protections)?;
            // New code blocks are complete and flushed before any existing entry point is patched.
            let mut order: Vec<_> = (0..plan.writes.len()).collect();
            order.sort_by_key(|&i| {
                (
                    !plan.writes[i].binary,
                    !(in_allocation(&record, plan.writes[i].address)
                        || within(globals.values(), plan.writes[i].address)),
                )
            });
            for i in order {
                cancel.check().map_err(|e| diag(plan.writes[i].line, e))?;
                make_writable(
                    &*self.memory,
                    &mut record,
                    plan.writes[i].address,
                    plan.writes[i].bytes.len(),
                )?;
                write_patch(
                    &*self.memory,
                    &mut record.info.patches[i],
                    &plan.writes[i].bytes,
                )?;
            }
            for page in &mut record.info.protections {
                if page.persistent {
                    set_protection(&*self.memory, page, PageProtection::EXECUTE_READ_WRITE)?;
                } else {
                    set_protection(&*self.memory, page, page.before)?;
                }
            }
            published.extend(plan.publish.clone());
            published.extend(plan.global_publish);
            for name in plan.global_remove {
                published.remove(&name);
            }
            record.info.symbols = plan.publish;
            // Successful global writes belong to the session, not to this activation.
            record
                .info
                .patches
                .retain(|p| !within(globals.values().chain(record.new_globals.iter()), p.address));
            for allocation in record.new_globals.drain(..) {
                self.globals.insert(
                    allocation.name.clone(),
                    GlobalAllocationInfo {
                        allocation,
                        target: record.info.target,
                        registered: true,
                        state: ActivationState::Enabled,
                        error: None,
                    },
                );
            }
            record.info.state = ActivationState::Enabled;
            Ok(())
        })();
        if check || result.is_err() {
            let restoration = self.restore(&mut record);
            if let Err(cleanup) = restoration {
                let message = format!(
                    "{}; cleanup failed: {cleanup}; activation {} requires recovery",
                    result
                        .as_ref()
                        .err()
                        .map(ToString::to_string)
                        .unwrap_or_else(|| "check finished".into()),
                    handle.id
                );
                record.info.error = Some(message.clone());
                self.active.insert(handle.id, record);
                return Err(diag(1, message));
            }
            result?;
            return Ok(None);
        }
        self.active.insert(handle.id, record);
        Ok(Some(handle))
    }
    fn overlap(&self, plan: &Plan) -> AaResult<()> {
        for other in self.active.values() {
            for patch in &other.info.patches {
                if plan
                    .writes
                    .iter()
                    .any(|w| overlaps(w.address, w.bytes.len(), patch.address, patch.before.len()))
                {
                    return Err(diag(
                        1,
                        format!("patch overlaps activation {}", other.info.handle.id),
                    ));
                }
            }
            for page in &other.info.protections {
                if page.persistent
                    && (plan
                        .writes
                        .iter()
                        .any(|w| overlaps(w.address, w.bytes.len(), page.address, 4096))
                        || plan
                            .protections
                            .iter()
                            .any(|&(a, n)| overlaps(a, n, page.address, 4096)))
                {
                    return Err(diag(1, "page protection is owned by another activation"));
                }
            }
            for &(a, n) in &plan.protections {
                // fullaccess changes complete pages, including its partial final page.
                let size = (n + (a & 4095) as usize).div_ceil(4096) * 4096;
                if other
                    .info
                    .patches
                    .iter()
                    .any(|p| overlaps(a & !4095, size, p.address, p.before.len()))
                {
                    return Err(diag(1, "fullaccess overlaps another activation"));
                }
            }
        }
        Ok(())
    }
    pub fn disable(
        &mut self,
        handle: ActivationHandle,
        expanded: Option<&str>,
        cancel: &Cancellation,
    ) -> AaResult<()> {
        self.disable_prepared(handle, expanded.map(PreparedScript::plain).as_ref(), cancel)
    }
    pub fn disable_prepared(
        &mut self,
        handle: ActivationHandle,
        expanded: Option<&PreparedScript>,
        cancel: &Cancellation,
    ) -> AaResult<()> {
        self.validate_handle(handle)?;
        let Some(mut record) = self.active.remove(&handle.id) else {
            return Ok(());
        };
        let result = (|| {
            if !self.memory.is_alive() {
                return self.forget_exited(&mut record);
            }
            if self.identity()? != record.info.target {
                return Err(diag(1, "target creation identity changed"));
            }
            if record.info.state == ActivationState::RecoveryRequired || record.patches_removed {
                return self.restore(&mut record);
            }
            let mut desired: Vec<Vec<u8>> = record
                .info
                .patches
                .iter()
                .map(|p| p.before.clone())
                .collect();
            let mut global_publish = BTreeMap::new();
            let mut global_remove = BTreeSet::new();
            if let Some(source) = expanded {
                let symbols = self.symbols.read().map_err(|e| diag(1, e))?.clone();
                let globals = self.global_snapshot()?;
                let plan = prepare(
                    &self.memory,
                    &symbols,
                    source,
                    &record.locals,
                    Resources {
                        private: &mut record.info.allocations,
                        globals: &globals,
                        created: &mut record.new_globals,
                        exports: self.export_namespace()?,
                    },
                    true,
                    cancel,
                )?;
                self.overlap(&plan)?;
                for read in &plan.reads {
                    read.verify(&*self.memory)?;
                }
                if !plan.publish.is_empty() {
                    return Err(diag(1, "disable cannot publish new symbols"));
                }
                global_publish = plan.global_publish;
                global_remove = plan.global_remove;
                capture_pages(&*self.memory, &mut record, &plan.writes, &plan.protections)?;
                for write in plan.writes {
                    if in_allocation(&record, write.address) {
                        continue;
                    }
                    let mut start = write.address;
                    let limit = write.address + write.bytes.len() as u64;
                    while start < limit {
                        if let Some((i, patch)) =
                            record.info.patches.iter().enumerate().find(|(_, p)| {
                                start >= p.address && start < p.address + p.before.len() as u64
                            })
                        {
                            let end = limit.min(patch.address + patch.before.len() as u64);
                            desired[i]
                                [(start - patch.address) as usize..(end - patch.address) as usize]
                                .copy_from_slice(
                                    &write.bytes[(start - write.address) as usize
                                        ..(end - write.address) as usize],
                                );
                            start = end;
                        } else {
                            let end = record
                                .info
                                .patches
                                .iter()
                                .filter(|p| p.address > start)
                                .map(|p| p.address)
                                .min()
                                .unwrap_or(limit)
                                .min(limit);
                            let mut before = vec![0; (end - start) as usize];
                            read_exact(&*self.memory, start, &mut before)
                                .map_err(|e| diag(write.line, e))?;
                            record.info.patches.push(PatchInfo {
                                address: start,
                                expected: before.clone(),
                                before,
                                modified: false,
                                flush_required: false,
                            });
                            desired.push(
                                write.bytes[(start - write.address) as usize
                                    ..(end - write.address) as usize]
                                    .to_vec(),
                            );
                            start = end;
                        }
                    }
                }
            }
            // Verify all owned bytes before beginning disable. No claim of multi-address atomicity.
            for patch in &record.info.patches {
                if !in_allocation(&record, patch.address) {
                    verify(&*self.memory, patch.address, &patch.expected)?;
                }
            }
            record.info.state = ActivationState::RecoveryRequired;
            for i in (0..record.info.patches.len()).rev() {
                if in_allocation(&record, record.info.patches[i].address) {
                    continue;
                }
                cancel.check().map_err(|e| diag(1, e))?;
                let address = record.info.patches[i].address;
                let size = record.info.patches[i].before.len();
                make_writable(&*self.memory, &mut record, address, size)?;
                write_patch(&*self.memory, &mut record.info.patches[i], &desired[i])?;
            }
            record.patches_removed = true;
            record.info.patches.clear();
            // Keep committed symbol operations with the cleanup journal, so a failed
            // release/protection restoration cannot lose them on the next retry.
            record.global_publish = global_publish;
            record.global_remove = global_remove;
            self.restore(&mut record)
        })();
        if let Err(error) = result {
            record.info.error = Some(error.to_string());
            self.active.insert(handle.id, record);
            return Err(error);
        }
        self.retired.insert(handle.id);
        Ok(())
    }
    /// Retry conditional restoration; it never evaluates user Lua.
    pub fn recover(&mut self, handle: ActivationHandle) -> AaResult<()> {
        self.validate_handle(handle)?;
        if let Some(record) = self.active.get_mut(&handle.id) {
            record.info.state = ActivationState::RecoveryRequired;
        }
        self.disable(handle, None, &Cancellation::default())
    }
    fn forget_exited(&self, record: &mut Activation) -> AaResult<()> {
        let mut symbols = self.symbols.write().map_err(|e| diag(1, e))?;
        for (name, address) in &record.info.symbols {
            if symbols.get(name) == Some(address) {
                symbols.remove(name);
            }
        }
        record.info.allocations.clear();
        record.new_globals.clear();
        record.info.patches.clear();
        record.info.protections.clear();
        record.info.symbols.clear();
        record.global_publish.clear();
        record.global_remove.clear();
        Ok(())
    }
    fn restore(&self, record: &mut Activation) -> AaResult<()> {
        if !self.memory.is_alive() {
            return self.forget_exited(record);
        }
        if self.identity()? != record.info.target {
            return Err(diag(1, "target identity changed; restoration refused"));
        }
        let mut errors = Vec::new();
        if !record.patches_removed {
            for i in (0..record.info.patches.len()).rev() {
                let patch = &record.info.patches[i];
                if in_allocation(record, patch.address)
                    || (!patch.modified && !patch.flush_required)
                {
                    continue;
                }
                let address = patch.address;
                let before = patch.before.clone();
                let result = (|| {
                    verify(&*self.memory, address, &record.info.patches[i].expected)?;
                    make_writable(&*self.memory, record, address, before.len())?;
                    write_patch(&*self.memory, &mut record.info.patches[i], &before)
                })();
                if let Err(e) = result {
                    errors.push(e.to_string());
                }
            }
        }
        for page in record.info.protections.iter_mut().rev() {
            if let Err(e) = set_protection(&*self.memory, page, page.before) {
                errors.push(e.to_string());
            }
        }
        if !errors.is_empty() {
            return Err(diag(1, errors.join("; ")));
        }
        record.patches_removed = true;
        record.info.patches.clear();
        record.info.protections.clear();
        let mut symbols = self.symbols.write().map_err(|e| diag(1, e))?;
        for (name, address) in &record.info.symbols {
            if symbols.get(name).is_some_and(|current| current != address) {
                return Err(diag(
                    1,
                    format!("registered symbol {name} changed ownership"),
                ));
            }
        }
        for name in record.info.symbols.keys() {
            symbols.remove(name);
        }
        record.info.symbols.clear();
        for name in record
            .global_publish
            .keys()
            .chain(record.global_remove.iter())
        {
            if symbols
                .get(name)
                .is_some_and(|a| *a != self.globals[name].allocation.address)
            {
                return Err(diag(1, format!("global symbol {name} changed ownership")));
            }
        }
        symbols.append(&mut record.global_publish);
        for name in std::mem::take(&mut record.global_remove) {
            symbols.remove(&name);
        }
        for i in (0..record.info.allocations.len()).rev() {
            match self.memory.release(record.info.allocations[i].address) {
                Ok(()) => {
                    record.info.allocations.remove(i);
                }
                Err(e) => errors.push(e.to_string()),
            }
        }
        for i in (0..record.new_globals.len()).rev() {
            match self.memory.release(record.new_globals[i].address) {
                Ok(()) => {
                    record.new_globals.remove(i);
                }
                Err(e) => errors.push(e.to_string()),
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(diag(1, errors.join("; ")))
        }
    }
}
fn overlaps(a: u64, n: usize, b: u64, m: usize) -> bool {
    a < b.saturating_add(m as u64) && b < a.saturating_add(n as u64)
}
fn in_allocation(record: &Activation, address: u64) -> bool {
    record
        .info
        .allocations
        .iter()
        .chain(record.new_globals.iter())
        .any(|a| address >= a.address && address < a.address + a.size as u64)
}
fn verify(memory: &dyn MemoryAccess, address: u64, expected: &[u8]) -> AaResult<()> {
    let mut actual = vec![0; expected.len()];
    read_exact(memory, address, &mut actual).map_err(|e| diag(1, e))?;
    if actual != expected {
        return Err(diag(
            1,
            format!("restoration conflict at 0x{address:X}; current bytes differ from the journal"),
        ));
    }
    Ok(())
}
fn capture_pages(
    memory: &dyn MemoryAccess,
    record: &mut Activation,
    writes: &[Write],
    full: &[(u64, usize)],
) -> AaResult<()> {
    let mut pages = BTreeMap::new();
    for (address, size, persistent) in writes
        .iter()
        .map(|w| (w.address, w.bytes.len(), false))
        .chain(full.iter().map(|&(a, n)| (a, n, true)))
    {
        checked_range(memory, address, size).map_err(|e| diag(1, e))?;
        let end = address
            .checked_add(size as u64)
            .ok_or_else(|| diag(1, "page range overflow"))?;
        let mut page = address & !4095;
        while page < end {
            if !in_allocation(record, page) {
                *pages.entry(page).or_insert(false) |= persistent;
            }
            page = page
                .checked_add(4096)
                .ok_or_else(|| diag(1, "page range overflow"))?;
        }
    }
    for (address, persistent) in pages {
        if let Some(page) = record
            .info
            .protections
            .iter_mut()
            .find(|p| p.address == address)
        {
            page.persistent |= persistent;
            continue;
        }
        let before = memory
            .protection(address)
            .map_err(|e| diag(1, e))?
            .protection;
        record.info.protections.push(ProtectionInfo {
            address,
            before,
            expected: before,
            persistent,
        });
    }
    Ok(())
}
fn set_protection(
    memory: &dyn MemoryAccess,
    page: &mut ProtectionInfo,
    desired: PageProtection,
) -> AaResult<()> {
    let current = memory
        .protection(page.address)
        .map_err(|e| diag(1, e))?
        .protection;
    if current != page.expected {
        return Err(diag(
            1,
            format!("page protection conflict at 0x{:X}", page.address),
        ));
    }
    if current != desired {
        memory
            .protect(page.address, 4096, desired)
            .map_err(|e| diag(1, e))?;
        page.expected = desired;
    }
    Ok(())
}
fn make_writable(
    memory: &dyn MemoryAccess,
    record: &mut Activation,
    address: u64,
    size: usize,
) -> AaResult<()> {
    for page in &mut record.info.protections {
        if overlaps(page.address, 4096, address, size) {
            set_protection(memory, page, PageProtection::EXECUTE_READ_WRITE)?;
        }
    }
    Ok(())
}
fn write_patch(memory: &dyn MemoryAccess, patch: &mut PatchInfo, bytes: &[u8]) -> AaResult<()> {
    verify(memory, patch.address, &patch.expected)?;
    let result = memory.write(patch.address, bytes);
    let transferred = match &result {
        Ok(n) => *n,
        Err(Error::Memory { transferred, .. }) => *transferred,
        Err(_) => 0,
    }
    .min(bytes.len());
    patch.expected[..transferred].copy_from_slice(&bytes[..transferred]);
    if transferred > 0 {
        patch.modified = patch.expected != patch.before;
        patch.flush_required = true;
    }
    // Flush even a partial write before reporting failure or attempting recovery.
    if transferred > 0 {
        memory
            .flush_instructions(patch.address, transferred)
            .map_err(|e| diag(1, e))?;
        patch.flush_required = false;
    }
    result.map_err(|e| diag(1, e))?;
    if transferred != bytes.len() {
        return Err(diag(
            1,
            format!(
                "partial write at 0x{:X}: {transferred}/{} bytes",
                patch.address,
                bytes.len()
            ),
        ));
    }
    verify(memory, patch.address, &patch.expected)
}
