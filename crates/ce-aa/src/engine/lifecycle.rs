use super::*;
use std::time::{Duration, Instant};

impl Engine {
    /// Mark before evaluating saved DISABLE Lua, so errors cannot replay side effects.
    pub fn begin_disable(&mut self, handle: ActivationHandle) -> AaResult<bool> {
        self.validate_handle(handle)?;
        if let Some(target) = self.active.get(&handle.id).map(|r| r.info.target)
            && self.memory.is_alive()
            && self.identity()? != target
        {
            return Err(diag(
                1,
                "target creation identity changed before stop logic",
            ));
        }
        let Some(record) = self.active.get_mut(&handle.id) else {
            return Ok(false);
        };
        if record.stop_started {
            return Ok(false);
        }
        record.stop_started = true;
        Ok(record.stop_opportunity)
    }
    pub fn stop_failed(&mut self, handle: ActivationHandle, error: &str) -> AaResult<()> {
        self.validate_handle(handle)?;
        if let Some(record) = self.active.get_mut(&handle.id) {
            record.stop_started = true;
            record.stop_applied = true;
            record.info.state = ActivationState::RecoveryRequired;
            record.info.error = Some(error.to_owned());
        }
        Ok(())
    }
    /// First phase: perform each saved stop action once, without waiting for threads.
    pub fn stop_prepared(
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
            if record.stop_applied {
                return Ok(());
            }
            record.stop_started = true;
            record.stop_applied = true;
            record.info.state = ActivationState::RecoveryRequired;
            record.cleanup_bytes = record
                .info
                .patches
                .iter()
                .map(|p| p.before.clone())
                .collect();
            if !record.stop_opportunity {
                return Ok(());
            }
            let Some(source) = expanded else {
                return Ok(());
            };
            let symbols = self.symbols.read().map_err(|e| diag(1, e))?.clone();
            let identity = self.identity()?;
            if self.globals.values().any(|g| g.target != identity) {
                return Err(diag(1, "global target identity changed"));
            }
            let globals = self
                .globals
                .iter()
                .map(|(name, g)| (name.clone(), g.allocation.clone()))
                .collect();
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
            // Automatic restoration conflicts must not prevent an independent stop flag write.
            let previous_pages = record.info.protections.len();
            self.capture_staged_pages(&mut record, &plan)?;
            self.adopt_stop_baselines(&mut record, previous_pages);
            record.global_publish = plan
                .global_publish
                .iter()
                .map(|(name, address)| (name.clone(), *address))
                .filter(|(name, _)| self.globals.contains_key(name))
                .collect();
            record.global_remove = plan.global_remove.clone();
            let mut stop = stages::StopPlan::new(plan, source.clone());
            if self.advance_stop(&mut record, &mut stop, cancel)? {
                record.stop_plan = Some(stop);
            }
            Ok(())
        })();
        if let Err(error) = &result {
            record.info.error = Some(error.to_string());
        }
        self.active.insert(handle.id, record);
        result
    }
    pub(super) fn write_stop(&mut self, record: &mut Activation, write: &Write) -> AaResult<()> {
        let mut start = write.address;
        let limit = start + write.bytes.len() as u64;
        while start < limit {
            let index = if let Some(index) = record
                .info
                .patches
                .iter()
                .position(|p| start >= p.address && start < p.address + p.before.len() as u64)
            {
                index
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
                read_exact(&*self.memory, start, &mut before).map_err(|e| diag(write.line, e))?;
                record.cleanup_bytes.push(before.clone());
                record.info.patches.push(PatchInfo {
                    address: start,
                    expected: before.clone(),
                    before,
                    modified: false,
                    flush_required: false,
                });
                record.info.patches.len() - 1
            };
            let patch = &record.info.patches[index];
            let end = limit.min(patch.address + patch.before.len() as u64);
            let offset = (start - patch.address) as usize;
            let length = (end - start) as usize;
            let mut expected = patch.expected[offset..offset + length].to_vec();
            if in_allocation(record, start) {
                // A worker may update its private data; only the explicit stop range is overwritten.
                read_exact(&*self.memory, start, &mut expected).map_err(|e| diag(write.line, e))?;
            }
            let mut segment = PatchInfo {
                address: start,
                before: expected.clone(),
                expected: expected.clone(),
                modified: false,
                flush_required: false,
            };
            self.make_stop_writable(record, start, length)?;
            let bytes =
                &write.bytes[(start - write.address) as usize..(end - write.address) as usize];
            let result = write_patch(&*self.memory, &mut segment, bytes);
            let patch = &mut record.info.patches[index];
            patch.expected[offset..offset + length].copy_from_slice(&segment.expected);
            patch.modified = patch.expected != patch.before;
            patch.flush_required |= segment.flush_required;
            // Completed stop writes persist. A failed partial write keeps its
            // original recovery bytes, restored only after every thread stops.
            if result.is_ok() {
                record.cleanup_bytes[index][offset..offset + length]
                    .copy_from_slice(&segment.expected);
            }
            result?;
            start = end;
        }
        Ok(())
    }
    /// Stop writes on distinct ranges can share a temporary protection journal.
    pub(super) fn synchronize_protection(
        &mut self,
        address: u64,
        previous: PageProtection,
        current: PageProtection,
    ) {
        for other in self.active.values_mut() {
            for page in &mut other.info.protections {
                if page.address == address && page.expected == previous && !page.persistent {
                    page.expected = current;
                }
            }
        }
    }
    fn adopt_stop_baselines(&self, record: &mut Activation, first: usize) {
        for page in &mut record.info.protections[first..] {
            if let Some(owner) =
                self.active
                    .values()
                    .flat_map(|r| &r.info.protections)
                    .find(|other| {
                        other.address == page.address
                            && other.expected == page.expected
                            && !other.persistent
                    })
            {
                page.before = owner.before;
            }
        }
    }
    fn make_stop_writable(
        &mut self,
        record: &mut Activation,
        address: u64,
        size: usize,
    ) -> AaResult<()> {
        for page in &mut record.info.protections {
            if overlaps(page.address, 4096, address, size) {
                let previous = page.expected;
                set_protection(&*self.memory, page, PageProtection::EXECUTE_READ_WRITE)?;
                self.synchronize_protection(page.address, previous, page.expected);
            }
        }
        Ok(())
    }
    /// Second phase: wait collectively, then restore journals and release resources.
    pub fn finish_disable(
        &mut self,
        handle: ActivationHandle,
        cancel: &Cancellation,
        timeout: Duration,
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
            let started = Instant::now();
            self.finish_stop_stages(&mut record, cancel, timeout)?;
            for id in self.active_executions(false)? {
                let remaining = timeout.saturating_sub(started.elapsed());
                if let Err(error) = self.executions.wait(id, Some(remaining), cancel) {
                    if !self.memory.is_alive() {
                        return self.forget_exited(&mut record);
                    }
                    return Err(diag(
                        1,
                        format!(
                            "{error}; activation {} retains its recovery resources",
                            handle.id
                        ),
                    ));
                }
            }
            self.restore(&mut record)
        })();
        if let Err(error) = result {
            if !self.memory.is_alive() {
                self.forget_exited(&mut record)?;
                self.retired.insert(handle.id);
                return Ok(());
            }
            record.info.error = Some(error.to_string());
            self.active.insert(handle.id, record);
            return Err(error);
        }
        self.retired.insert(handle.id);
        Ok(())
    }
}
