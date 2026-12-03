use crate::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{BufReader, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::AtomicU64,
};

pub const SNAPSHOT_VERSION: u32 = 3;
pub(crate) const MAX_JSON: u64 = 16 * 1024 * 1024;
pub(crate) const NONE: u64 = u64::MAX;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SnapshotMode {
    ExactPool,
    CandidateWindows,
    MemoryRegions,
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SamplingMode {
    #[default]
    Fixed,
    Rediscover,
}
macro_rules! parse_enum { ($ty:ty, $($name:literal => $variant:expr),+) => {
    impl std::str::FromStr for $ty { type Err = Error; fn from_str(s: &str) -> Result<Self> {
        match s { $($name => Ok($variant),)+ _ => Err(invalid(format!("invalid {}: {s}", stringify!($ty)))) }
    }}
}; }
parse_enum!(SnapshotMode, "exact-pool"=>Self::ExactPool,"candidate-windows"=>Self::CandidateWindows,"memory-regions"=>Self::MemoryRegions);
parse_enum!(SamplingMode, "fixed"=>Self::Fixed,"rediscover"=>Self::Rediscover);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum SnapshotSource {
    Scan {
        value_type: ValueType,
        query: ScanQuery,
        #[serde(default)]
        options: ScanOptions,
    },
    CurrentScan,
    Table {
        #[serde(default)]
        ids: Vec<u32>,
    },
    Addresses {
        path: PathBuf,
    },
    Regions {
        #[serde(default)]
        options: ScanOptions,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotRequest {
    pub output: PathBuf,
    pub mode: SnapshotMode,
    #[serde(default)]
    pub sampling: SamplingMode,
    pub source: SnapshotSource,
    #[serde(default)]
    pub before: Option<u64>,
    #[serde(default)]
    pub after: Option<u64>,
    #[serde(default = "one")]
    pub frames: u64,
    #[serde(default)]
    pub interval_ms: u64,
    #[serde(default)]
    pub append: bool,
    #[serde(default = "workers")]
    pub workers: usize,
    #[serde(default = "budget")]
    pub memory_budget: usize,
    #[serde(default = "chunk")]
    pub chunk_size: usize,
}
fn one() -> u64 {
    1
}
fn workers() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get().min(4))
}
fn budget() -> usize {
    256 * 1024 * 1024
}
fn chunk() -> usize {
    1024 * 1024
}
impl SnapshotRequest {
    pub fn requires_v2(&self) -> bool {
        let options_new = |o: &ScanOptions| o.copy_on_write.is_some() || o.address_suffix.is_some();
        match &self.source {
            SnapshotSource::Scan { query, options, .. } => {
                options_new(options)
                    || query.rounding != FloatMatchMode::Native
                    || matches!(
                        query.mode,
                        ScanMode::GreaterThan
                            | ScanMode::LessThan
                            | ScanMode::IncreasedBy
                            | ScanMode::DecreasedBy
                    )
            }
            SnapshotSource::Regions { options } => options_new(options),
            _ => false,
        }
    }
    pub fn new(output: PathBuf, mode: SnapshotMode, source: SnapshotSource) -> Self {
        Self {
            output,
            mode,
            source,
            sampling: SamplingMode::Fixed,
            before: None,
            after: None,
            frames: 1,
            interval_ms: 0,
            append: false,
            workers: workers(),
            memory_budget: budget(),
            chunk_size: chunk(),
        }
    }
    pub fn definition(&self) -> Result<serde_json::Value> {
        let mut r = self.clone();
        r.output = PathBuf::new();
        r.append = false;
        r.frames = 1;
        r.interval_ms = 0;
        if let SnapshotSource::Scan { options, .. } | SnapshotSource::Regions { options } =
            &mut r.source
        {
            options.snapshot_root = PathBuf::new();
            options.workers = workers();
            options.memory_budget = budget();
            options.chunk_size = chunk();
        }
        serde_json::to_value(r).map_err(json_error)
    }
    pub fn validate(&self) -> Result<()> {
        if self.frames == 0 || self.frames > 1_000_000 || (self.frames > 1 && self.interval_ms == 0)
        {
            return Err(invalid(
                "frames must be 1..1000000; multiple frames require interval_ms > 0",
            ));
        }
        if self.workers == 0
            || self.workers > 64
            || self.memory_budget < 32 * 1024 * 1024
            || self.chunk_size == 0
            || self.chunk_size > MAX_JSON as usize
            || self.chunk_size > self.memory_budget / 16 / self.workers
        {
            return Err(invalid(
                "invalid capture workers/budget/chunk size (budget minimum 32 MiB)",
            ));
        }
        if self.mode == SnapshotMode::CandidateWindows
            && (self.before.is_none() || self.after.is_none())
        {
            return Err(invalid(
                "candidate-windows requires explicit before and after",
            ));
        }
        if self.mode != SnapshotMode::CandidateWindows
            && (self.before.is_some() || self.after.is_some())
        {
            return Err(invalid("before/after only apply to candidate-windows"));
        }
        match (&self.mode, &self.source) {
            (SnapshotMode::MemoryRegions, SnapshotSource::Regions { options }) => {
                if options.start >= options.end
                    || (options.start == 0 && options.end == u64::MAX && options.module.is_none())
                {
                    return Err(invalid(
                        "memory-regions requires an explicit range or module",
                    ));
                }
            }
            (SnapshotMode::MemoryRegions, _) | (_, SnapshotSource::Regions { .. }) => {
                return Err(invalid("regions source requires memory-regions mode"));
            }
            (SnapshotMode::ExactPool, SnapshotSource::Scan { query, .. })
                if query.mode == ScanMode::Exact => {}
            (SnapshotMode::ExactPool, SnapshotSource::CurrentScan) => {}
            (SnapshotMode::ExactPool, _) => {
                return Err(invalid("exact-pool requires an exact scan source"));
            }
            _ => {}
        }
        if self.sampling == SamplingMode::Rediscover
            && matches!(self.source, SnapshotSource::CurrentScan)
        {
            return Err(invalid("rediscover requires an explicit first-scan recipe"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotAddress {
    #[serde(default)]
    pub id: Option<String>,
    pub address: String,
    pub value_type: ValueType,
    #[serde(default)]
    pub length: Option<usize>,
    #[serde(default)]
    pub label: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SnapshotIdentity {
    pub pid: u32,
    pub creation_time: u64,
    pub pointer_width: usize,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotModule {
    pub name: String,
    #[serde(with = "super::hex")]
    pub base: u64,
    pub size: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotRegion {
    #[serde(with = "super::hex")]
    pub base: u64,
    pub size: u64,
    pub readable: bool,
    pub writable: bool,
    pub executable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copy_on_write: Option<bool>,
    pub kind: RegionKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub win32: Option<Win32RegionMetadata>,
}
impl From<MemoryRegion> for SnapshotRegion {
    fn from(r: MemoryRegion) -> Self {
        Self {
            base: r.base,
            size: r.size,
            readable: r.readable,
            writable: r.writable,
            executable: r.executable,
            copy_on_write: r.copy_on_write,
            kind: r.kind,
            win32: r.win32,
        }
    }
}
impl From<&SnapshotRegion> for MemoryRegion {
    fn from(r: &SnapshotRegion) -> Self {
        Self {
            base: r.base,
            size: r.size,
            readable: r.readable,
            writable: r.writable,
            executable: r.executable,
            copy_on_write: r.copy_on_write,
            kind: r.kind,
            win32: r.win32,
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowRegions {
    pub regions: Vec<SnapshotRegion>,
    pub region_query_errors: Vec<RegionQueryError>,
    pub region_metadata_complete: Option<bool>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotFile {
    pub name: String,
    pub bytes: u64,
    pub sha256: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotFrameRef {
    pub directory: String,
    pub sha256: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotManifest {
    pub version: u32,
    pub tool_version: String,
    pub identity: SnapshotIdentity,
    pub request: SnapshotRequest,
    pub frames: Vec<SnapshotFrameRef>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SnapshotStats {
    pub records: u64,
    pub valid_records: u64,
    pub matching_records: u64,
    pub requested_bytes: u64,
    pub readable_bytes: u64,
    pub read_attempt_bytes: u64,
    pub read_transferred_bytes: u64,
    pub discovery_complete: bool,
    pub capture_complete: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region_metadata_complete: Option<bool>,
    pub discovery_seconds: f64,
    pub sample_seconds: f64,
    pub publish_seconds: f64,
    pub file_bytes: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotFrame {
    pub version: u32,
    pub index: u64,
    pub mode: SnapshotMode,
    pub sampling: SamplingMode,
    pub scheduled_us: u64,
    pub started_us: u64,
    pub finished_us: u64,
    pub overrun_us: u64,
    pub interval_ms: u64,
    pub workers: usize,
    pub memory_budget: usize,
    pub chunk_size: usize,
    pub stats: SnapshotStats,
    pub scan: Option<ScanMetadata>,
    pub source_sha256: Option<String>,
    pub modules: Vec<SnapshotModule>,
    pub regions: Vec<SnapshotRegion>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region_query: Option<RegionQueryInfo>,
    pub skipped: Vec<String>,
    pub files: Vec<SnapshotFile>,
}
#[derive(Debug, Default)]
pub struct SnapshotProgress {
    pub frames: AtomicU64,
    pub records: AtomicU64,
    pub bytes: AtomicU64,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct SnapshotReport {
    pub output: PathBuf,
    pub frames_written: u64,
    pub total_frames: u64,
    pub complete: bool,
    pub last: SnapshotStats,
}

// The fixed-size selection index is 48 little-endian bytes per row. NONE denotes
// an unresolved address or an implicit scan source. Windows may span many blocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Selection {
    pub address: u64,
    pub ty: u64,
    pub width: u64,
    pub source: u64,
    pub start: u64,
    pub length: u64,
}
impl Selection {
    pub fn write(&self, w: &mut impl Write) -> Result<()> {
        for n in [
            self.address,
            self.ty,
            self.width,
            self.source,
            self.start,
            self.length,
        ] {
            w.write_all(&n.to_le_bytes())?;
        }
        Ok(())
    }
    pub fn read(r: &mut impl Read) -> Result<Option<Self>> {
        let mut b = [0; 48];
        if r.read(&mut b[..1])? == 0 {
            return Ok(None);
        }
        r.read_exact(&mut b[1..])?;
        let mut v = b.as_chunks::<8>().0.iter().map(|s| u64::from_le_bytes(*s));
        Ok(Some(Self {
            address: v.next().unwrap(),
            ty: v.next().unwrap(),
            width: v.next().unwrap(),
            source: v.next().unwrap(),
            start: v.next().unwrap(),
            length: v.next().unwrap(),
        }))
    }
}
pub(crate) fn type_code(t: ValueType) -> u64 {
    match t {
        ValueType::U8 => 0,
        ValueType::I8 => 1,
        ValueType::U16 => 2,
        ValueType::I16 => 3,
        ValueType::U32 => 4,
        ValueType::I32 => 5,
        ValueType::U64 => 6,
        ValueType::I64 => 7,
        ValueType::F32 => 8,
        ValueType::F64 => 9,
        ValueType::Utf8 => 10,
        ValueType::Utf16 => 11,
        ValueType::Bytes => 12,
    }
}
pub(crate) fn code_type(n: u64) -> Result<ValueType> {
    match n {
        0 => Ok(ValueType::U8),
        1 => Ok(ValueType::I8),
        2 => Ok(ValueType::U16),
        3 => Ok(ValueType::I16),
        4 => Ok(ValueType::U32),
        5 => Ok(ValueType::I32),
        6 => Ok(ValueType::U64),
        7 => Ok(ValueType::I64),
        8 => Ok(ValueType::F32),
        9 => Ok(ValueType::F64),
        10 => Ok(ValueType::Utf8),
        11 => Ok(ValueType::Utf16),
        12 => Ok(ValueType::Bytes),
        _ => Err(invalid("invalid snapshot value type")),
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct SourceRow {
    pub key: String,
    pub expression: AddressExpr,
    pub label: Option<String>,
    pub error: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotBlock {
    #[serde(with = "super::hex")]
    pub base: u64,
    pub length: u64,
    pub data_offset: u64,
    pub valid_offset: u64,
    pub started_us: u64,
    pub finished_us: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotSample {
    pub key: String,
    #[serde(with = "super::hex")]
    pub address: u64,
    pub value_type: ValueType,
    pub bytes: String,
    pub valid: String,
    pub value: Option<String>,
    pub matches: Option<bool>,
    pub source: serde_json::Value,
    #[serde(with = "super::hex")]
    pub window_start: u64,
    pub window_length: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_sha256: Option<String>,
    pub window_validity_sha256: Option<String>,
}
pub(crate) fn hex_bytes(bytes: &[u8]) -> String {
    const H: &[u8] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(H[(b >> 4) as usize] as char);
        s.push(H[(b & 15) as usize] as char);
    }
    s
}
pub(crate) fn bitmap(valid: &[u8]) -> Vec<u8> {
    let mut b = vec![0; valid.len().div_ceil(8)];
    for (i, &v) in valid.iter().enumerate() {
        if v != 0 {
            b[i / 8] |= 1 << (i % 8);
        }
    }
    b
}
pub(crate) fn json_error(e: serde_json::Error) -> Error {
    invalid(e.to_string())
}
pub(crate) fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    if path.metadata()?.len() > MAX_JSON {
        return Err(invalid("JSON metadata exceeds 16 MiB"));
    }
    serde_json::from_reader(BufReader::new(File::open(path)?)).map_err(json_error)
}
pub(crate) fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| invalid("missing output directory"))?;
    let mut f = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(&mut f, value).map_err(json_error)?;
    f.write_all(b"\n")?;
    if f.as_file().metadata()?.len() > MAX_JSON {
        return Err(invalid(
            "JSON metadata exceeds 16 MiB; start a new sequence",
        ));
    }
    f.as_file().sync_all()?;
    f.persist(path).map_err(|e| e.error)?;
    Ok(())
}
pub(crate) fn digest(path: &Path) -> Result<SnapshotFile> {
    digest_with_cancel(path, &Cancellation::default())
}
pub(crate) fn digest_with_cancel(path: &Path, cancel: &Cancellation) -> Result<SnapshotFile> {
    let mut r = BufReader::new(File::open(path)?);
    let mut h = Sha256::new();
    let mut b = [0; 65536];
    loop {
        cancel.check()?;
        let n = r.read(&mut b)?;
        if n == 0 {
            break;
        }
        h.update(&b[..n]);
    }
    Ok(SnapshotFile {
        name: path
            .file_name()
            .and_then(|x| x.to_str())
            .ok_or_else(|| invalid("non-UTF8 snapshot filename"))?
            .into(),
        bytes: path.metadata()?.len(),
        sha256: hex_bytes(&h.finalize()),
    })
}
pub(crate) fn child(root: &Path, name: &str) -> Result<PathBuf> {
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\', ':']) {
        return Err(invalid("invalid snapshot member name"));
    }
    let path = root.join(name);
    if path.symlink_metadata()?.file_type().is_symlink() {
        return Err(invalid("snapshot members cannot be symlinks"));
    }
    Ok(path)
}
