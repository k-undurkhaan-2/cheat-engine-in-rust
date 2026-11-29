use crate::{
    BytePattern, Cancellation, Error, MemoryAccess, RegionKind, Result, ValueType, invalid,
};
use serde::Serialize;
use std::{
    cmp::Ordering,
    fs::File,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, AtomicUsize, Ordering as AtomicOrdering},
    },
    time::Instant,
};
use tempfile::TempDir;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScanMode {
    Exact,
    Range,
    Unknown,
    Changed,
    Unchanged,
    Increased,
    Decreased,
}
impl std::str::FromStr for ScanMode {
    type Err = Error;
    fn from_str(value: &str) -> Result<Self> {
        match value {
            "exact" => Ok(Self::Exact),
            "range" => Ok(Self::Range),
            "unknown" => Ok(Self::Unknown),
            "changed" => Ok(Self::Changed),
            "unchanged" => Ok(Self::Unchanged),
            "increased" => Ok(Self::Increased),
            "decreased" => Ok(Self::Decreased),
            _ => Err(invalid("unknown scan mode")),
        }
    }
}
#[derive(Clone, Debug)]
pub struct ScanQuery {
    pub mode: ScanMode,
    pub value: String,
    pub upper: Option<String>,
    pub epsilon: f64,
}
impl ScanQuery {
    pub fn exact(value: impl Into<String>) -> Self {
        Self {
            mode: ScanMode::Exact,
            value: value.into(),
            upper: None,
            epsilon: 0.0,
        }
    }
    pub fn mode(mode: ScanMode) -> Self {
        Self {
            mode,
            value: String::new(),
            upper: None,
            epsilon: 0.0,
        }
    }
}
#[derive(Clone, Debug)]
pub struct ScanOptions {
    pub start: u64,
    pub end: u64,
    pub alignment: Option<usize>,
    pub workers: usize,
    pub memory_budget: usize,
    pub chunk_size: usize,
    pub writable: Option<bool>,
    pub executable: Option<bool>,
    pub kind: Option<RegionKind>,
    pub module: Option<String>,
    pub snapshot_root: PathBuf,
}
impl Default for ScanOptions {
    fn default() -> Self {
        Self {
            start: 0,
            end: u64::MAX,
            alignment: None,
            workers: std::thread::available_parallelism().map_or(1, |n| n.get().min(4)),
            memory_budget: 256 * 1024 * 1024,
            chunk_size: 1024 * 1024,
            writable: None,
            executable: None,
            kind: None,
            module: None,
            snapshot_root: std::env::temp_dir().join("cer-scans"),
        }
    }
}
#[derive(Debug, Default)]
pub struct ScanProgress {
    pub completed_bytes: AtomicU64,
    pub total_bytes: AtomicU64,
}
#[derive(Debug, Clone, Default, Serialize)]
pub struct ScanTimings {
    /// Sum of worker wall times, which overlap when workers run concurrently.
    pub read_seconds: f64,
    pub match_seconds: f64,
    pub snapshot_seconds: f64,
}
#[derive(Debug, Clone, Default, Serialize)]
pub struct ScanStats {
    pub matches: u64,
    pub scanned_bytes: u64,
    pub unreadable_bytes: u64,
    pub complete: bool,
    pub elapsed_seconds: f64,
    pub snapshot_bytes: u64,
    /// Peak logical file bytes while the old and staged generations coexist.
    pub peak_snapshot_bytes: u64,
    pub worker_timings: ScanTimings,
}
#[derive(Debug, Serialize)]
pub struct ScanResult {
    pub address: u64,
    pub value: String,
}
#[derive(Clone)]
struct Block {
    base: u64,
    body: usize,
    read_len: usize,
    matches: u64,
    unreadable: u64,
    timings: ScanTimings,
}
struct Generation {
    directory: TempDir,
    blocks: Vec<Block>,
    stats: ScanStats,
}
pub struct ScanSession {
    memory: Arc<dyn MemoryAccess>,
    pub value_type: ValueType,
    pub options: ScanOptions,
    generation: Option<Generation>,
    width: usize,
    pub progress: Arc<ScanProgress>,
}
struct Predicate {
    query: ScanQuery,
    low: Vec<u8>,
    high: Vec<u8>,
    pattern: Option<BytePattern>,
    width: usize,
}
impl Predicate {
    fn new(ty: ValueType, query: &ScanQuery, first: bool, previous_width: usize) -> Result<Self> {
        if !query.epsilon.is_finite() || query.epsilon < 0.0 {
            return Err(invalid("epsilon must be finite and non-negative"));
        }
        if first
            && matches!(
                query.mode,
                ScanMode::Changed | ScanMode::Unchanged | ScanMode::Increased | ScanMode::Decreased
            )
        {
            return Err(invalid("comparison requires an earlier scan"));
        }
        if !first && query.mode == ScanMode::Unknown {
            return Err(invalid("unknown initial value is a first-scan operation"));
        }
        if ty.width().is_none() && query.mode != ScanMode::Exact {
            return Err(invalid("string and byte scans support exact matching only"));
        }
        let pattern = if ty == ValueType::Bytes {
            Some(BytePattern::parse(&query.value)?)
        } else {
            None
        };
        let low = if matches!(query.mode, ScanMode::Exact | ScanMode::Range) && pattern.is_none() {
            ty.encode(&query.value)?
        } else {
            Vec::new()
        };
        let high = if query.mode == ScanMode::Range {
            ty.encode(
                query
                    .upper
                    .as_deref()
                    .ok_or_else(|| invalid("range needs an upper value"))?,
            )?
        } else {
            Vec::new()
        };
        let width = ty
            .width()
            .unwrap_or_else(|| pattern.as_ref().map_or(low.len(), |p| p.bytes.len()));
        if width == 0 {
            return Err(invalid("empty scan value"));
        }
        if !first && width != previous_width {
            return Err(invalid("rescan value width must match the first scan"));
        }
        if query.mode == ScanMode::Range
            && !matches!(
                ty.compare(&low, &high, 0.0),
                Some(Ordering::Less | Ordering::Equal)
            )
        {
            return Err(invalid("invalid range bounds"));
        }
        Ok(Self {
            query: query.clone(),
            low,
            high,
            pattern,
            width,
        })
    }
    fn matches(&self, ty: ValueType, current: &[u8], previous: &[u8]) -> bool {
        let compare = |a, b| ty.compare(a, b, self.query.epsilon);
        match self.query.mode {
            ScanMode::Unknown => true,
            ScanMode::Exact => self.pattern.as_ref().map_or_else(
                || compare(current, &self.low) == Some(Ordering::Equal),
                |p| p.matches(current),
            ),
            ScanMode::Range => {
                matches!(
                    compare(current, &self.low),
                    Some(Ordering::Greater | Ordering::Equal)
                ) && matches!(
                    compare(current, &self.high),
                    Some(Ordering::Less | Ordering::Equal)
                )
            }
            // Change tracking compares stored representations, making NaN and signed zero deterministic.
            ScanMode::Changed => current != previous,
            ScanMode::Unchanged => current == previous,
            ScanMode::Increased => compare(current, previous) == Some(Ordering::Greater),
            ScanMode::Decreased => compare(current, previous) == Some(Ordering::Less),
        }
    }
}
fn block_path(directory: &Path, index: usize) -> PathBuf {
    directory.join(format!("{index:08x}.bin"))
}
fn bit(mask: &[u8], index: usize) -> bool {
    mask[index / 8] & (1 << (index % 8)) != 0
}
fn set_bit(mask: &mut [u8], index: usize) {
    mask[index / 8] |= 1 << (index % 8);
}

impl ScanSession {
    pub fn new(memory: Arc<dyn MemoryAccess>, value_type: ValueType, options: ScanOptions) -> Self {
        Self {
            memory,
            value_type,
            options,
            generation: None,
            width: 0,
            progress: Arc::default(),
        }
    }
    pub fn stats(&self) -> Option<&ScanStats> {
        self.generation.as_ref().map(|g| &g.stats)
    }
    pub fn first(&mut self, query: ScanQuery, cancel: &Cancellation) -> Result<ScanStats> {
        self.run(query, true, cancel)
    }
    pub fn next(&mut self, query: ScanQuery, cancel: &Cancellation) -> Result<ScanStats> {
        if self.generation.is_none() {
            return Err(invalid("no previous scan"));
        }
        self.run(query, false, cancel)
    }
    fn run(&mut self, query: ScanQuery, first: bool, cancel: &Cancellation) -> Result<ScanStats> {
        let started = Instant::now();
        cancel.check()?;
        let predicate = Predicate::new(self.value_type, &query, first, self.width)?;
        let workers = self.options.workers;
        if workers == 0 || workers > 64 {
            return Err(invalid("workers must be between 1 and 64"));
        }
        let capacity = self.options.memory_budget / workers / 8;
        let chunk = self.options.chunk_size.min(capacity / 2);
        if chunk == 0 || predicate.width > chunk || self.options.start >= self.options.end {
            return Err(invalid(
                "invalid memory budget, chunk size, value size or address range",
            ));
        }
        let alignment = self
            .options
            .alignment
            .unwrap_or(self.value_type.width().unwrap_or(1));
        if alignment == 0 {
            return Err(invalid("alignment must be positive"));
        }
        let blocks = if first {
            self.make_blocks(chunk, predicate.width)?
        } else {
            self.generation
                .as_ref()
                .expect("checked generation")
                .blocks
                .clone()
        };
        std::fs::create_dir_all(&self.options.snapshot_root)?;
        let stage = tempfile::Builder::new()
            .prefix("scan-")
            .tempdir_in(&self.options.snapshot_root)?;
        let previous = if first {
            None
        } else {
            self.generation.as_ref().map(|g| g.directory.path())
        };
        self.progress
            .completed_bytes
            .store(0, AtomicOrdering::Relaxed);
        self.progress.total_bytes.store(
            blocks.iter().map(|b| b.body as u64).sum(),
            AtomicOrdering::Relaxed,
        );
        let cursor = AtomicUsize::new(0);
        let outputs: Mutex<Vec<Option<Block>>> = Mutex::new(vec![None; blocks.len()]);
        let error = Mutex::new(None);
        std::thread::scope(|scope| {
            for _ in 0..workers.min(blocks.len().max(1)) {
                scope.spawn(|| {
                    let mut buffers = Buffers::default();
                    loop {
                        if error.lock().expect("worker error lock").is_some() {
                            break;
                        }
                        let index = cursor.fetch_add(1, AtomicOrdering::Relaxed);
                        if index >= blocks.len() {
                            break;
                        }
                        let result = process_block(
                            &*self.memory,
                            &blocks[index],
                            index,
                            stage.path(),
                            previous,
                            &predicate,
                            self.value_type,
                            alignment,
                            cancel,
                            &mut buffers,
                        );
                        match result {
                            Ok(block) => {
                                self.progress
                                    .completed_bytes
                                    .fetch_add(block.body as u64, AtomicOrdering::Relaxed);
                                outputs.lock().expect("worker output lock")[index] = Some(block);
                            }
                            Err(e) => {
                                *error.lock().expect("worker error lock") = Some(e);
                                break;
                            }
                        }
                    }
                });
            }
        });
        if let Some(e) = error.into_inner().expect("worker error lock") {
            return Err(e);
        }
        cancel.check()?;
        if !self.memory.is_alive() {
            return Err(Error::ProcessExited);
        }
        let blocks: Vec<Block> = outputs
            .into_inner()
            .expect("worker output lock")
            .into_iter()
            .map(|b| b.expect("completed block"))
            .collect();
        let unreadable_bytes = blocks.iter().map(|b| b.unreadable).sum();
        let snapshot_bytes: u64 = blocks
            .iter()
            .map(|b| (b.read_len + b.body.div_ceil(8)) as u64)
            .sum();
        let stats = ScanStats {
            matches: blocks.iter().map(|b| b.matches).sum(),
            scanned_bytes: blocks.iter().map(|b| b.body as u64).sum(),
            unreadable_bytes,
            complete: unreadable_bytes == 0
                && (first || self.generation.as_ref().is_some_and(|g| g.stats.complete)),
            elapsed_seconds: started.elapsed().as_secs_f64(),
            snapshot_bytes,
            peak_snapshot_bytes: snapshot_bytes
                + self
                    .generation
                    .as_ref()
                    .map_or(0, |g| g.stats.snapshot_bytes),
            worker_timings: ScanTimings {
                read_seconds: blocks.iter().map(|b| b.timings.read_seconds).sum(),
                match_seconds: blocks.iter().map(|b| b.timings.match_seconds).sum(),
                snapshot_seconds: blocks.iter().map(|b| b.timings.snapshot_seconds).sum(),
            },
        };
        self.width = predicate.width;
        self.generation = Some(Generation {
            directory: stage,
            blocks,
            stats: stats.clone(),
        });
        Ok(stats)
    }
    fn make_blocks(&self, chunk: usize, width: usize) -> Result<Vec<Block>> {
        let mut start = self.options.start;
        let mut end = self.options.end;
        if let Some(name) = &self.options.module {
            let module = self
                .memory
                .modules()?
                .into_iter()
                .find(|m| m.name.eq_ignore_ascii_case(name))
                .ok_or_else(|| invalid("module not found"))?;
            start = start.max(module.base);
            end = end.min(module.base.saturating_add(module.size));
        }
        let mut ranges: Vec<(u64, u64)> = Vec::new();
        for region in self.memory.regions()? {
            if !region.readable
                || self.options.writable.is_some_and(|v| v != region.writable)
                || self
                    .options
                    .executable
                    .is_some_and(|v| v != region.executable)
                || self.options.kind.is_some_and(|v| v != region.kind)
            {
                continue;
            }
            let low = start.max(region.base);
            let high = end.min(region.base.saturating_add(region.size));
            if low >= high {
                continue;
            }
            if let Some(last) = ranges.last_mut()
                && last.1 == low
            {
                last.1 = high;
                continue;
            }
            ranges.push((low, high));
        }
        let mut blocks = Vec::new();
        for (mut base, end) in ranges {
            while base < end {
                let body = (end - base).min(chunk as u64) as usize;
                let read_len = (end - base).min((body + width - 1) as u64) as usize;
                blocks.push(Block {
                    base,
                    body,
                    read_len,
                    matches: 0,
                    unreadable: 0,
                    timings: ScanTimings::default(),
                });
                base += body as u64;
            }
        }
        Ok(blocks)
    }
    pub fn page(&self, offset: u64, limit: usize) -> Result<Vec<ScanResult>> {
        if limit > 100_000 {
            return Err(invalid("page limit exceeds 100000"));
        }
        let generation = self
            .generation
            .as_ref()
            .ok_or_else(|| invalid("no scan results"))?;
        let mut remaining = offset;
        let mut output = Vec::new();
        for (index, block) in generation.blocks.iter().enumerate() {
            if remaining >= block.matches {
                remaining -= block.matches;
                continue;
            }
            let mut file = File::open(block_path(generation.directory.path(), index))?;
            let mut data = vec![0; block.read_len];
            let mut mask = vec![0; block.body.div_ceil(8)];
            file.read_exact(&mut data)?;
            file.read_exact(&mut mask)?;
            for i in 0..block.body {
                if !bit(&mask, i) {
                    continue;
                }
                if remaining > 0 {
                    remaining -= 1;
                    continue;
                }
                if output.len() == limit {
                    return Ok(output);
                }
                output.push(ScanResult {
                    address: block.base + i as u64,
                    value: self.value_type.format(&data[i..i + self.width]),
                });
            }
        }
        Ok(output)
    }
}

#[derive(Default)]
struct Buffers {
    data: Vec<u8>,
    valid: Vec<u8>,
    old: Vec<u8>,
    old_mask: Vec<u8>,
    mask: Vec<u8>,
}
#[allow(clippy::too_many_arguments)]
fn process_block(
    memory: &dyn MemoryAccess,
    block: &Block,
    index: usize,
    output: &Path,
    previous: Option<&Path>,
    predicate: &Predicate,
    ty: ValueType,
    alignment: usize,
    cancel: &Cancellation,
    b: &mut Buffers,
) -> Result<Block> {
    cancel.check()?;
    let read_started = Instant::now();
    b.data.resize(block.read_len, 0);
    b.data.fill(0);
    b.valid.resize(block.read_len, 0);
    b.valid.fill(0);
    match memory.read_into(block.base, &mut b.data) {
        Ok(count) if count == block.read_len => b.valid.fill(1),
        Err(Error::ProcessExited) => return Err(Error::ProcessExited),
        _ => {
            let mut offset = 0;
            while offset < block.read_len {
                cancel.check()?;
                let address = block.base + offset as u64;
                let size = (4096 - (address % 4096) as usize).min(block.read_len - offset);
                let count = match memory.read_into(address, &mut b.data[offset..offset + size]) {
                    Ok(n) => n,
                    Err(Error::Memory { transferred, .. }) => transferred,
                    Err(Error::ProcessExited) => return Err(Error::ProcessExited),
                    Err(e) => return Err(e),
                }
                .min(size);
                b.valid[offset..offset + count].fill(1);
                offset += size;
            }
        }
    }
    let read_seconds = read_started.elapsed().as_secs_f64();
    let snapshot_started = Instant::now();
    let mask_len = block.body.div_ceil(8);
    b.mask.resize(mask_len, 0);
    b.mask.fill(0);
    if let Some(previous) = previous {
        b.old.resize(block.read_len, 0);
        b.old_mask.resize(mask_len, 0);
        let mut file = File::open(block_path(previous, index))?;
        file.read_exact(&mut b.old)?;
        file.read_exact(&mut b.old_mask)?;
    }
    let snapshot_read_seconds = snapshot_started.elapsed().as_secs_f64();
    let match_started = Instant::now();
    let mut matches = 0;
    for i in 0..block.body {
        if i % 65536 == 0 {
            cancel.check()?;
        }
        if !(block.base + i as u64).is_multiple_of(alignment as u64)
            || i + predicate.width > block.read_len
            || (previous.is_some() && !bit(&b.old_mask, i))
        {
            continue;
        }
        if b.valid[i..i + predicate.width].contains(&0) {
            continue;
        }
        let old = if previous.is_some() {
            &b.old[i..i + predicate.width]
        } else {
            &[]
        };
        if predicate.matches(ty, &b.data[i..i + predicate.width], old) {
            set_bit(&mut b.mask, i);
            matches += 1;
        }
    }
    let match_seconds = match_started.elapsed().as_secs_f64();
    let snapshot_started = Instant::now();
    let mut file = File::create(block_path(output, index))?;
    file.write_all(&b.data)?;
    file.write_all(&b.mask)?;
    file.flush()?;
    Ok(Block {
        matches,
        unreadable: b.valid[..block.body].iter().filter(|v| **v == 0).count() as u64,
        timings: ScanTimings {
            read_seconds,
            match_seconds,
            snapshot_seconds: snapshot_read_seconds + snapshot_started.elapsed().as_secs_f64(),
        },
        ..block.clone()
    })
}
