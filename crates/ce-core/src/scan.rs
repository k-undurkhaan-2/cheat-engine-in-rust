use crate::{
    BytePattern, Cancellation, Error, MemoryAccess, RegionKind, Result, ValueType, invalid,
};
use serde::{Deserialize, Serialize};
use std::{
    cmp::Ordering,
    fs::File,
    io::{BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, AtomicUsize, Ordering as AtomicOrdering},
    },
    time::Instant,
};
use tempfile::TempDir;
#[path = "scan_page.rs"]
mod paging;
pub use paging::ScanSample;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ScanMode {
    Exact,
    Range,
    Unknown,
    Changed,
    Unchanged,
    Increased,
    Decreased,
    GreaterThan,
    LessThan,
    IncreasedBy,
    DecreasedBy,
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
            "greater-than" => Ok(Self::GreaterThan),
            "less-than" => Ok(Self::LessThan),
            "increased-by" => Ok(Self::IncreasedBy),
            "decreased-by" => Ok(Self::DecreasedBy),
            _ => Err(invalid("unknown scan mode")),
        }
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FloatMatchMode {
    #[default]
    Native,
    Rounded,
    ExtremeRounded,
    Truncated,
}
impl FloatMatchMode {
    fn is_native(&self) -> bool {
        *self == Self::Native
    }
}
impl std::str::FromStr for FloatMatchMode {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self> {
        match s {
            "native" => Ok(Self::Native),
            "rounded" => Ok(Self::Rounded),
            "extreme-rounded" => Ok(Self::ExtremeRounded),
            "truncated" => Ok(Self::Truncated),
            _ => Err(invalid("invalid float rounding mode")),
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ScanQuery {
    pub mode: ScanMode,
    #[serde(default)]
    pub value: String,
    #[serde(default)]
    pub upper: Option<String>,
    #[serde(default)]
    pub epsilon: f64,
    #[serde(default, skip_serializing_if = "FloatMatchMode::is_native")]
    pub rounding: FloatMatchMode,
}
impl ScanQuery {
    pub fn exact(value: impl Into<String>) -> Self {
        Self {
            mode: ScanMode::Exact,
            value: value.into(),
            upper: None,
            epsilon: 0.0,
            rounding: FloatMatchMode::Native,
        }
    }
    pub fn mode(mode: ScanMode) -> Self {
        Self {
            mode,
            value: String::new(),
            upper: None,
            epsilon: 0.0,
            rounding: FloatMatchMode::Native,
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct ScanOptions {
    #[serde(with = "crate::snapshot::hex")]
    pub start: u64,
    #[serde(with = "crate::snapshot::hex")]
    pub end: u64,
    pub alignment: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address_suffix: Option<String>,
    pub workers: usize,
    pub memory_budget: usize,
    pub chunk_size: usize,
    pub writable: Option<bool>,
    pub executable: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub copy_on_write: Option<bool>,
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
            address_suffix: None,
            workers: std::thread::available_parallelism().map_or(1, |n| n.get().min(4)),
            memory_budget: 256 * 1024 * 1024,
            chunk_size: 1024 * 1024,
            writable: None,
            executable: None,
            copy_on_write: None,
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
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ScanTimings {
    /// Sum of worker wall times, which overlap when workers run concurrently.
    pub read_seconds: f64,
    pub match_seconds: f64,
    pub snapshot_seconds: f64,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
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
enum SnapshotStorage {
    Empty,
    Dense,
    Sparse,
}
#[derive(Clone, Copy, Default)]
struct SnapshotLocation {
    file: usize,
    offset: u64,
}
#[derive(Clone)]
struct Block {
    base: u64,
    body: usize,
    read_len: usize,
    matches: u64,
    unreadable: u64,
    timings: ScanTimings,
    storage: SnapshotStorage,
    snapshot_bytes: u64,
    location: SnapshotLocation,
    started_us: u64,
    finished_us: u64,
}
struct Generation {
    directory: TempDir,
    blocks: Vec<Block>,
    stats: ScanStats,
    metadata: ScanMetadata,
    cumulative: Vec<u64>,
    page_cache: Mutex<Option<paging::DenseCache>>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanMetadata {
    pub pid: u32,
    pub pointer_width: usize,
    pub creation_time: Option<u64>,
    pub value_type: ValueType,
    pub width: usize,
    pub query: ScanQuery,
    pub options: ScanOptions,
    pub started_us: u64,
    pub finished_us: u64,
    pub first: bool,
}

/// Owns a generation independently of subsequent scans or session teardown.
#[derive(Clone)]
pub struct ScanView(Arc<Generation>);
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanReadBlock {
    #[serde(with = "crate::snapshot::hex")]
    pub base: u64,
    pub length: usize,
    pub started_us: u64,
    pub finished_us: u64,
    pub unreadable_bytes: u64,
}
impl ScanView {
    pub fn read_blocks(&self) -> impl Iterator<Item = ScanReadBlock> + '_ {
        self.0
            .blocks
            .iter()
            .filter(|b| b.started_us != 0)
            .map(|b| ScanReadBlock {
                base: b.base,
                length: b.read_len,
                started_us: b.started_us,
                finished_us: b.finished_us,
                unreadable_bytes: b.unreadable,
            })
    }
    pub fn metadata(&self) -> &ScanMetadata {
        &self.0.metadata
    }
    pub fn stats(&self) -> &ScanStats {
        &self.0.stats
    }
    pub fn visit(
        &self,
        cancel: &Cancellation,
        mut visit: impl FnMut(u64, &[u8]) -> Result<()>,
    ) -> Result<()> {
        let width = self.0.metadata.width;
        for block in &self.0.blocks {
            cancel.check()?;
            if block.matches == 0 {
                continue;
            }
            let mut file = std::io::BufReader::new(open_snapshot(self.0.directory.path(), block)?);
            match block.storage {
                SnapshotStorage::Sparse => {
                    let mut record = vec![0; 8 + width];
                    for ordinal in 0..block.matches {
                        if ordinal % 4096 == 0 {
                            cancel.check()?;
                        }
                        file.read_exact(&mut record)?;
                        let i = sparse_offset(&record, block, width)?;
                        visit(block.base + i as u64, &record[8..])?;
                    }
                }
                SnapshotStorage::Dense => {
                    let mut data = vec![0; block.read_len];
                    let mut mask = vec![0; block.body.div_ceil(8)];
                    file.read_exact(&mut data)?;
                    file.read_exact(&mut mask)?;
                    for (ordinal, i) in candidate_offsets(&mask).enumerate() {
                        if ordinal % 4096 == 0 {
                            cancel.check()?;
                        }
                        visit(block.base + i as u64, &data[i..i + width])?;
                    }
                }
                SnapshotStorage::Empty => {}
            }
        }
        Ok(())
    }
}
pub struct ScanSession {
    memory: Arc<dyn MemoryAccess>,
    pub value_type: ValueType,
    pub options: ScanOptions,
    generation: Option<Arc<Generation>>,
    width: usize,
    pub progress: Arc<ScanProgress>,
}
pub(crate) struct Predicate {
    query: ScanQuery,
    low: Vec<u8>,
    high: Vec<u8>,
    pattern: Option<BytePattern>,
    width: usize,
    float: Option<super::scan_float::FloatMatcher>,
}
impl Predicate {
    pub(crate) fn new(
        ty: ValueType,
        query: &ScanQuery,
        first: bool,
        previous_width: usize,
    ) -> Result<Self> {
        if !query.epsilon.is_finite() || query.epsilon < 0.0 {
            return Err(invalid("epsilon must be finite and non-negative"));
        }
        if first
            && matches!(
                query.mode,
                ScanMode::Changed
                    | ScanMode::Unchanged
                    | ScanMode::Increased
                    | ScanMode::Decreased
                    | ScanMode::IncreasedBy
                    | ScanMode::DecreasedBy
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
        let low = if matches!(
            query.mode,
            ScanMode::Exact
                | ScanMode::Range
                | ScanMode::GreaterThan
                | ScanMode::LessThan
                | ScanMode::IncreasedBy
                | ScanMode::DecreasedBy
        ) && pattern.is_none()
        {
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
            float: super::scan_float::FloatMatcher::new(ty, query)?,
        })
    }
    #[inline(always)]
    pub(crate) fn matches(&self, ty: ValueType, current: &[u8], previous: &[u8]) -> bool {
        // These modes have the same representation semantics for every float
        // policy. Keep their hot path independent of the larger value matcher.
        match self.query.mode {
            ScanMode::Unknown => return true,
            ScanMode::Changed => return current != previous,
            ScanMode::Unchanged => return current == previous,
            _ => {}
        }
        let compare = |a, b| ty.compare(a, b, self.query.epsilon);
        if let Some(float) = &self.float {
            return float.matches(ty, &self.query, current, previous, &self.low, &self.high);
        }
        match self.query.mode {
            ScanMode::Unknown | ScanMode::Changed | ScanMode::Unchanged => unreachable!(),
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
            ScanMode::Increased => compare(current, previous) == Some(Ordering::Greater),
            ScanMode::Decreased => compare(current, previous) == Some(Ordering::Less),
            ScanMode::GreaterThan => compare(current, &self.low) == Some(Ordering::Greater),
            ScanMode::LessThan => compare(current, &self.low) == Some(Ordering::Less),
            ScanMode::IncreasedBy | ScanMode::DecreasedBy => super::scan_float::delta_matches(
                ty,
                current,
                previous,
                &self.low,
                self.query.mode == ScanMode::DecreasedBy,
                self.query.epsilon,
            ),
        }
    }
}
fn snapshot_path(directory: &Path, file: usize) -> PathBuf {
    directory.join(format!("worker-{file:02x}.bin"))
}
fn open_snapshot(directory: &Path, block: &Block) -> Result<File> {
    let mut file = File::open(snapshot_path(directory, block.location.file))?;
    file.seek(SeekFrom::Start(block.location.offset))?;
    Ok(file)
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
    pub fn view(&self) -> Result<ScanView> {
        self.generation
            .clone()
            .map(ScanView)
            .ok_or_else(|| invalid("no scan results"))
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
        let started_us = crate::unix_micros();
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
        let mut alignment = self
            .options
            .alignment
            .unwrap_or(self.value_type.width().unwrap_or(1));
        if alignment == 0 {
            return Err(invalid("alignment must be positive"));
        }
        let suffix = AddressSuffix::parse(self.options.address_suffix.as_deref())?;
        if suffix.is_some() && self.options.alignment.is_none() {
            alignment = 1;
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
        let worker_ids = AtomicUsize::new(0);
        let flush_seconds = Mutex::new(0.0);
        let outputs: Mutex<Vec<Option<Block>>> = Mutex::new(vec![None; blocks.len()]);
        let error = Mutex::new(None);
        std::thread::scope(|scope| {
            for _ in 0..workers.min(blocks.len().max(1)) {
                scope.spawn(|| {
                    let mut buffers = Buffers::default();
                    let mut writer = SnapshotWriter {
                        directory: stage.path(),
                        location: SnapshotLocation {
                            file: worker_ids.fetch_add(1, AtomicOrdering::Relaxed),
                            offset: 0,
                        },
                        capacity: chunk.min(64 * 1024),
                        file: None,
                    };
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
                            &mut writer,
                            previous,
                            &predicate,
                            self.value_type,
                            alignment,
                            suffix,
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
                    let started = Instant::now();
                    if let Err(e) = writer.flush() {
                        *error.lock().expect("worker error lock") = Some(e);
                    }
                    *flush_seconds.lock().expect("worker flush timing lock") +=
                        started.elapsed().as_secs_f64();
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
        let snapshot_bytes: u64 = blocks.iter().map(|b| b.snapshot_bytes).sum();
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
                snapshot_seconds: blocks
                    .iter()
                    .map(|b| b.timings.snapshot_seconds)
                    .sum::<f64>()
                    + flush_seconds
                        .into_inner()
                        .expect("worker flush timing lock"),
            },
        };
        self.width = predicate.width;
        let mut count = 0;
        let cumulative = blocks
            .iter()
            .map(|block| {
                count += block.matches;
                count
            })
            .collect();
        self.generation = Some(Arc::new(Generation {
            cumulative,
            page_cache: Mutex::new(None),
            directory: stage,
            blocks,
            stats: stats.clone(),
            metadata: ScanMetadata {
                pid: self.memory.pid(),
                pointer_width: self.memory.pointer_width(),
                creation_time: self.memory.creation_time().ok(),
                value_type: self.value_type,
                width: predicate.width,
                query,
                options: self.options.clone(),
                started_us,
                finished_us: crate::unix_micros(),
                first,
            },
        }));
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
                || self
                    .options
                    .copy_on_write
                    .is_some_and(|v| region.copy_on_write != Some(v))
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
                    storage: SnapshotStorage::Empty,
                    snapshot_bytes: 0,
                    location: SnapshotLocation::default(),
                    started_us: 0,
                    finished_us: 0,
                });
                base += body as u64;
            }
        }
        Ok(blocks)
    }
    pub fn page(&self, offset: u64, limit: usize) -> Result<Vec<ScanResult>> {
        self.view()?.page(offset, limit)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct AddressSuffix {
    mask: u64,
    value: u64,
}
impl AddressSuffix {
    pub fn parse(input: Option<&str>) -> Result<Option<Self>> {
        let Some(input) = input else {
            return Ok(None);
        };
        let input = input
            .strip_prefix("0x")
            .or_else(|| input.strip_prefix("0X"))
            .unwrap_or(input);
        if input.is_empty() || input.len() > 16 || !input.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(invalid("address suffix must contain 1..16 hex digits"));
        }
        let value = u64::from_str_radix(input, 16).map_err(|e| invalid(e.to_string()))?;
        let mask = u64::MAX >> (64 - input.len() * 4);
        Ok(Some(Self { mask, value }))
    }
    pub fn matches(self, address: u64) -> bool {
        address & self.mask == self.value
    }
}

#[derive(Default)]
struct Buffers {
    data: Vec<u8>,
    valid: Vec<u8>,
    old: Vec<u8>,
    old_mask: Vec<u8>,
    mask: Vec<u8>,
    sparse: Vec<u8>,
}

struct SnapshotWriter<'a> {
    directory: &'a Path,
    location: SnapshotLocation,
    capacity: usize,
    file: Option<BufWriter<File>>,
}
impl SnapshotWriter<'_> {
    fn write_all(&mut self, bytes: &[u8]) -> Result<()> {
        if self.file.is_none() {
            self.file = Some(BufWriter::with_capacity(
                self.capacity,
                File::create(snapshot_path(self.directory, self.location.file))?,
            ));
        }
        self.file
            .as_mut()
            .expect("opened snapshot")
            .write_all(bytes)?;
        self.location.offset += bytes.len() as u64;
        Ok(())
    }
    fn flush(&mut self) -> Result<()> {
        if let Some(file) = &mut self.file {
            file.flush()?;
        }
        Ok(())
    }
}

fn candidate_offsets(mask: &[u8]) -> impl Iterator<Item = usize> + '_ {
    mask.iter().enumerate().flat_map(|(byte, &bits)| {
        let mut remaining = bits;
        std::iter::from_fn(move || {
            if remaining == 0 {
                return None;
            }
            let bit = remaining.trailing_zeros() as usize;
            remaining &= remaining - 1;
            Some(byte * 8 + bit)
        })
    })
}

fn sparse_offset(record: &[u8], block: &Block, width: usize) -> Result<usize> {
    let offset = usize::try_from(u64::from_le_bytes(
        record[..8].try_into().expect("offset width"),
    ))
    .map_err(|_| invalid("snapshot offset overflow"))?;
    if offset >= block.body
        || offset
            .checked_add(width)
            .is_none_or(|end| end > block.read_len)
    {
        return Err(invalid("snapshot offset outside block"));
    }
    Ok(offset)
}

fn load_previous(directory: &Path, block: &Block, width: usize, b: &mut Buffers) -> Result<()> {
    let mut file = open_snapshot(directory, block)?;
    b.old.resize(block.read_len, 0);
    b.old_mask.resize(block.body.div_ceil(8), 0);
    match block.storage {
        SnapshotStorage::Dense => {
            file.read_exact(&mut b.old)?;
            file.read_exact(&mut b.old_mask)?;
        }
        SnapshotStorage::Sparse => {
            b.old_mask.fill(0);
            b.sparse.resize(block.snapshot_bytes as usize, 0);
            file.read_exact(&mut b.sparse)?;
            for record in b.sparse.chunks_exact(8 + width) {
                let i = sparse_offset(record, block, width)?;
                b.old[i..i + width].copy_from_slice(&record[8..]);
                set_bit(&mut b.old_mask, i);
            }
        }
        SnapshotStorage::Empty => return Err(invalid("empty snapshot has no file")),
    }
    Ok(())
}

fn save_snapshot(
    writer: &mut SnapshotWriter<'_>,
    width: usize,
    matches: u64,
    b: &mut Buffers,
) -> Result<(SnapshotStorage, u64, SnapshotLocation)> {
    if matches == 0 {
        return Ok((SnapshotStorage::Empty, 0, SnapshotLocation::default()));
    }
    let dense_bytes = (b.data.len() + b.mask.len()) as u64;
    let sparse_bytes = matches.saturating_mul((8 + width) as u64);
    let location = writer.location;
    let (storage, bytes) = if sparse_bytes < dense_bytes {
        b.sparse.clear();
        b.sparse.reserve(sparse_bytes as usize);
        for i in candidate_offsets(&b.mask) {
            b.sparse.extend_from_slice(&(i as u64).to_le_bytes());
            b.sparse.extend_from_slice(&b.data[i..i + width]);
        }
        writer.write_all(&b.sparse)?;
        (SnapshotStorage::Sparse, sparse_bytes)
    } else {
        writer.write_all(&b.data)?;
        writer.write_all(&b.mask)?;
        (SnapshotStorage::Dense, dense_bytes)
    };
    Ok((storage, bytes, location))
}
#[allow(clippy::too_many_arguments)]
fn process_block(
    memory: &dyn MemoryAccess,
    block: &Block,
    writer: &mut SnapshotWriter<'_>,
    previous: Option<&Path>,
    predicate: &Predicate,
    ty: ValueType,
    alignment: usize,
    suffix: Option<AddressSuffix>,
    cancel: &Cancellation,
    b: &mut Buffers,
) -> Result<Block> {
    cancel.check()?;
    if previous.is_some() && block.matches == 0 {
        return Ok(Block {
            unreadable: 0,
            started_us: 0,
            finished_us: 0,
            timings: ScanTimings::default(),
            ..block.clone()
        });
    }
    let read_started = Instant::now();
    let started_us = crate::unix_micros();
    b.data.resize(block.read_len, 0);
    let all_read = match memory.read_into(block.base, &mut b.data) {
        Ok(count) if count == block.read_len => true,
        Err(Error::ProcessExited) => return Err(Error::ProcessExited),
        _ => {
            b.valid.resize(block.read_len, 0);
            b.valid.fill(0);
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
            false
        }
    };
    let read_seconds = read_started.elapsed().as_secs_f64();
    let finished_us = crate::unix_micros();
    let snapshot_started = Instant::now();
    let mask_len = block.body.div_ceil(8);
    b.mask.resize(mask_len, 0);
    b.mask.fill(0);
    if let Some(previous) = previous {
        load_previous(previous, block, predicate.width, b)?;
    }
    let snapshot_read_seconds = snapshot_started.elapsed().as_secs_f64();
    let match_started = Instant::now();
    // Select optional filtering and native exact matching once per block.
    // The common exact loop need not dispatch rounding or scan modes per value.
    let native_exact = predicate.query.mode == ScanMode::Exact
        && predicate.float.is_none()
        && predicate.pattern.is_none();
    type BlockMatcher = fn(
        &Block,
        bool,
        &Predicate,
        ValueType,
        usize,
        Option<AddressSuffix>,
        bool,
        &Cancellation,
        &mut Buffers,
    ) -> Result<u64>;
    let matcher: BlockMatcher = match (suffix.is_some(), native_exact) {
        (true, true) => match_block::<true, true>,
        (true, false) => match_block::<true, false>,
        (false, true) => match_block::<false, true>,
        (false, false) => match_block::<false, false>,
    };
    let matches = matcher(
        block,
        previous.is_some(),
        predicate,
        ty,
        alignment,
        suffix,
        all_read,
        cancel,
        b,
    )?;
    let match_seconds = match_started.elapsed().as_secs_f64();
    let snapshot_started = Instant::now();
    let (storage, snapshot_bytes, location) = save_snapshot(writer, predicate.width, matches, b)?;
    Ok(Block {
        matches,
        started_us,
        finished_us,
        unreadable: if all_read {
            0
        } else {
            b.valid[..block.body].iter().filter(|v| **v == 0).count() as u64
        },
        storage,
        snapshot_bytes,
        location,
        timings: ScanTimings {
            read_seconds,
            match_seconds,
            snapshot_seconds: snapshot_read_seconds + snapshot_started.elapsed().as_secs_f64(),
        },
        ..block.clone()
    })
}

#[allow(clippy::too_many_arguments)]
fn match_block<const FILTER_SUFFIX: bool, const NATIVE_EXACT: bool>(
    block: &Block,
    previous: bool,
    predicate: &Predicate,
    ty: ValueType,
    alignment: usize,
    suffix: Option<AddressSuffix>,
    all_read: bool,
    cancel: &Cancellation,
    b: &mut Buffers,
) -> Result<u64> {
    let mut matches = 0;
    let first_offset = (alignment as u64 - block.base % alignment as u64) % alignment as u64;
    for (ordinal, i) in (first_offset as usize..block.body)
        .step_by(alignment)
        .enumerate()
    {
        if ordinal % 16384 == 0 {
            cancel.check()?;
        }
        if i + predicate.width > block.read_len || (previous && !bit(&b.old_mask, i)) {
            continue;
        }
        if FILTER_SUFFIX && suffix.is_some_and(|suffix| !suffix.matches(block.base + i as u64)) {
            continue;
        }
        if !all_read && b.valid[i..i + predicate.width].contains(&0) {
            continue;
        }
        let accepted = if NATIVE_EXACT {
            ty.compare(
                &b.data[i..i + predicate.width],
                &predicate.low,
                predicate.query.epsilon,
            ) == Some(Ordering::Equal)
        } else {
            let old = if previous {
                &b.old[i..i + predicate.width]
            } else {
                &[]
            };
            predicate.matches(ty, &b.data[i..i + predicate.width], old)
        };
        if accepted {
            set_bit(&mut b.mask, i);
            matches += 1;
        }
    }
    Ok(matches)
}
