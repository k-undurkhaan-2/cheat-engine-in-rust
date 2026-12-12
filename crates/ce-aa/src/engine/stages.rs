use super::*;
use std::time::{Duration, Instant};

pub(super) struct StopPlan {
    plan: Plan,
    source: PreparedScript,
    lower: usize,
    next: usize,
    pending: Option<(u64, Option<u64>, usize)>,
}
impl StopPlan {
    pub(super) fn new(plan: Plan, source: PreparedScript) -> Self {
        Self {
            plan,
            source,
            lower: 0,
            next: 0,
            pending: None,
        }
    }
}
impl Engine {
    pub(super) fn capture_staged_pages(
        &self,
        record: &mut Activation,
        plan: &Plan,
    ) -> AaResult<()> {
        let persistent: BTreeSet<_> = record
            .info
            .protections
            .iter()
            .filter(|p| p.persistent)
            .map(|p| p.address)
            .collect();
        capture_pages(&*self.memory, record, &plan.writes, &plan.protections)?;
        for page in &mut record.info.protections {
            // Preflight later fullaccess ranges, but do not apply them before their stage.
            page.persistent = persistent.contains(&page.address);
        }
        Ok(())
    }
    fn finish_stage_pages(
        &self,
        record: &mut Activation,
        plan: &Plan,
        lower: usize,
        upper: usize,
        restore_temporary: bool,
    ) -> AaResult<()> {
        for page in &mut record.info.protections {
            if plan.protections.iter().any(|p| {
                p.line >= lower && p.line < upper && overlaps(page.address, 4096, p.address, p.size)
            }) {
                page.persistent = true;
            }
            if !page.persistent && !restore_temporary {
                continue;
            }
            let desired = if page.persistent {
                PageProtection::EXECUTE_READ_WRITE
            } else {
                page.before
            };
            set_protection(&*self.memory, page, desired)?;
        }
        Ok(())
    }
    pub(super) fn commit_enable(
        &mut self,
        record: &mut Activation,
        plan: &Plan,
        source: &PreparedScript,
        symbols: &BTreeMap<String, u64>,
        globals: &BTreeMap<String, Allocation>,
        cancel: &Cancellation,
    ) -> AaResult<()> {
        for read in &plan.reads {
            read.verify(&*self.memory)?;
        }
        // Save every patch and protection before the first executable stage.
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
        self.capture_staged_pages(record, plan)?;
        let barriers: Vec<_> = plan
            .threads
            .iter()
            .filter(|t| matches!(t.mode, ThreadMode::Wait { .. }))
            .collect();
        let mut expected_symbols = symbols.clone();
        let mut lower = 0;
        let mut published_once = false;
        for barrier in barriers.into_iter().map(Some).chain(std::iter::once(None)) {
            if self.identity()? != record.info.target {
                return Err(diag(1, "target identity changed before staged write"));
            }
            let upper = barrier.map_or(usize::MAX, |t| t.line);
            let mut published = self.symbols.write().map_err(|e| diag(1, e))?;
            if *published != expected_symbols {
                return Err(diag(
                    1,
                    "symbols changed while preparing or waiting for activation",
                ));
            }
            let mut order: Vec<_> = (0..plan.writes.len())
                .filter(|&i| plan.writes[i].line >= lower && plan.writes[i].line < upper)
                .collect();
            order.sort_by_key(|&i| {
                (
                    !plan.writes[i].binary,
                    !(in_allocation(record, plan.writes[i].address)
                        || within(globals.values(), plan.writes[i].address)),
                    plan.writes[i].line,
                )
            });
            for i in order {
                let write = &plan.writes[i];
                cancel.check().map_err(|e| diag(write.line, e))?;
                make_writable(&*self.memory, record, write.address, write.bytes.len())?;
                write_patch(&*self.memory, &mut record.info.patches[i], &write.bytes)?;
            }
            self.finish_stage_pages(record, plan, lower, upper, true)?;
            if !published_once {
                for name in plan.global_publish.keys().chain(plan.global_remove.iter()) {
                    record.global_rollback.insert(
                        name.clone(),
                        (
                            published.get(name).copied(),
                            plan.global_publish.get(name).copied(),
                        ),
                    );
                }
                published.extend(plan.publish.clone());
                published.extend(plan.global_publish.clone());
                for name in &plan.global_remove {
                    published.remove(name);
                }
                record.info.symbols = plan.publish.clone();
                expected_symbols = published.clone();
                published_once = true;
            }
            drop(published);
            if let Some(thread) = barrier {
                let ThreadMode::Wait { timeout_ms } = thread.mode else {
                    unreachable!()
                };
                let id = self.start_thread(record, thread, source, cancel)?;
                self.executions
                    .wait(id, timeout_ms.map(Duration::from_millis), cancel)
                    .map_err(|e| diag(thread.line, e))?;
                lower = thread.line + 1;
            }
        }
        for thread in &plan.threads {
            if thread.mode == ThreadMode::Async {
                self.start_thread(record, thread, source, cancel)?;
            }
        }
        Ok(())
    }
    /// Commit one DISABLE stage and register its wait without blocking other stop actions.
    pub(super) fn advance_stop(
        &mut self,
        record: &mut Activation,
        stop: &mut StopPlan,
        cancel: &Cancellation,
    ) -> AaResult<bool> {
        if self.identity()? != record.info.target {
            return Err(diag(1, "target identity changed before staged stop"));
        }
        let barrier = stop
            .plan
            .threads
            .iter()
            .enumerate()
            .skip(stop.next)
            .find(|(_, t)| matches!(t.mode, ThreadMode::Wait { .. }));
        let upper = barrier.map_or(usize::MAX, |(_, t)| t.line);
        let mut writes: Vec<_> = stop
            .plan
            .writes
            .iter()
            .filter(|w| w.line >= stop.lower && w.line < upper)
            .collect();
        writes.sort_by_key(|w| (!w.binary, w.line));
        for write in writes {
            cancel.check().map_err(|e| diag(write.line, e))?;
            self.write_stop(record, write)?;
        }
        self.finish_stage_pages(record, &stop.plan, stop.lower, upper, false)?;
        if let Some((index, thread)) = barrier {
            let ThreadMode::Wait { timeout_ms } = thread.mode else {
                unreachable!()
            };
            let id = self.start_thread(record, thread, &stop.source, cancel)?;
            stop.pending = Some((id, timeout_ms, thread.line));
            stop.lower = thread.line + 1;
            stop.next = index + 1;
            return Ok(true);
        }
        for thread in &stop.plan.threads {
            if thread.mode == ThreadMode::Async {
                self.start_thread(record, thread, &stop.source, cancel)?;
            }
        }
        Ok(false)
    }
    pub(super) fn finish_stop_stages(
        &mut self,
        record: &mut Activation,
        cancel: &Cancellation,
        timeout: Duration,
    ) -> AaResult<()> {
        let Some(mut stop) = record.stop_plan.take() else {
            return Ok(());
        };
        let started = Instant::now();
        while let Some((id, configured, line)) = stop.pending.take() {
            let remaining = timeout.saturating_sub(started.elapsed());
            let limit = configured
                .map(Duration::from_millis)
                .map_or(remaining, |v| v.min(remaining));
            self.executions
                .wait(id, Some(limit), cancel)
                .map_err(|e| diag(line, e))?;
            if started.elapsed() >= timeout {
                return Err(diag(
                    line,
                    "disable wait budget exhausted; remaining stop stages were not applied",
                ));
            }
            if !self.advance_stop(record, &mut stop, cancel)? {
                break;
            }
        }
        // A failed wait drops uncommitted stop stages. Recovery only waits and cleans journals.
        Ok(())
    }
}
