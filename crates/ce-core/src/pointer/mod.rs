//! Versioned on-disk pointer maps and cross-session path results.
mod command;
mod map;
mod search;
mod storage;
use crate::*;
pub use command::*;
pub use map::PointerMap;
pub use search::{PointerResults, rescan_pointers, scan_pointers};
use serde::{Deserialize, Serialize};
use std::{path::PathBuf, sync::atomic::AtomicU64};
pub use storage::FileDigest;

pub const POINTER_VERSION: u32 = 1;
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PointerMapRequest {
    pub output: PathBuf,
    pub options: ScanOptions,
}
impl Default for PointerMapRequest {
    fn default() -> Self {
        Self {
            output: PathBuf::new(),
            options: ScanOptions::default(),
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum PointerRoot {
    Module {
        name: String,
        #[serde(with = "crate::snapshot::hex")]
        rva: u64,
    },
    Absolute {
        #[serde(with = "crate::snapshot::hex")]
        address: u64,
        identity: SnapshotIdentity,
    },
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PointerPath {
    pub root: PointerRoot,
    /// Dereference order, opposite to the order of Offset elements in a CT.
    pub offsets: Vec<i64>,
}
impl PointerPath {
    pub fn address_expr(&self) -> AddressExpr {
        let base = match &self.root {
            PointerRoot::Module { name, rva } => format!("\"{name}\"+{rva:X}"),
            PointerRoot::Absolute { address, .. } => format!("{address:X}"),
        };
        AddressExpr {
            base,
            offsets: self.offsets.iter().rev().copied().collect(),
        }
    }
    pub fn add_to_table(
        &self,
        table: &mut CheatTable,
        description: &str,
        ty: ValueType,
        parent: Option<u32>,
    ) -> Result<u32> {
        let expr = self.address_expr();
        let id = table.add(description, ty, &expr.base, parent)?;
        let offsets = expr
            .offsets
            .iter()
            .map(|n| {
                if *n < 0 {
                    format!("-{:X}", n.unsigned_abs())
                } else {
                    format!("{n:X}")
                }
            })
            .collect::<Vec<_>>()
            .join(",");
        table.set(id, "offsets", &offsets)?;
        Ok(id)
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PointerScanRequest {
    pub output: PathBuf,
    #[serde(with = "crate::snapshot::hex")]
    pub target: u64,
    pub max_depth: usize,
    pub min_offset: i64,
    pub max_offset: i64,
    pub alignment: Option<usize>,
    pub module_roots: bool,
    pub absolute_roots: bool,
    pub root_modules: Vec<String>,
    pub absolute_start: u64,
    pub absolute_end: u64,
    pub max_results: Option<u64>,
    pub memory_budget: usize,
}
impl Default for PointerScanRequest {
    fn default() -> Self {
        Self {
            output: PathBuf::new(),
            target: 0,
            max_depth: 5,
            min_offset: 0,
            max_offset: 0x800,
            alignment: None,
            module_roots: true,
            absolute_roots: true,
            root_modules: Vec::new(),
            absolute_start: 0,
            absolute_end: u64::MAX,
            max_results: None,
            memory_budget: 256 * 1024 * 1024,
        }
    }
}
impl PointerScanRequest {
    pub fn validate(&self) -> Result<()> {
        if self.max_depth == 0
            || self.max_depth > 64
            || self.min_offset > self.max_offset
            || self.alignment == Some(0)
            || self.memory_budget < 32 * 1024 * 1024
            || self.absolute_start >= self.absolute_end
            || (!self.module_roots && !self.absolute_roots)
        {
            return Err(invalid(
                "invalid pointer depth (1..64), offset bounds, roots, alignment or budget (minimum 32 MiB)",
            ));
        }
        Ok(())
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PointerStatus {
    Matched,
    Unconfirmed,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PointerMatch {
    pub path: PointerPath,
    pub status: PointerStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PointerReport {
    pub records: u64,
    pub matched: u64,
    pub unconfirmed: u64,
    pub mismatched: u64,
    pub visited: u64,
    pub source_complete: bool,
    pub search_complete: bool,
    pub truncated: bool,
    pub truncation_reason: Option<String>,
    pub elapsed_seconds: f64,
    pub file_bytes: u64,
    pub peak_file_bytes: u64,
}
#[derive(Debug, Default)]
pub struct PointerProgress {
    pub bytes: AtomicU64,
    pub records: AtomicU64,
    pub visited: AtomicU64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PointerMapInfo {
    pub version: u32,
    pub identity: SnapshotIdentity,
    pub source: serde_json::Value,
    pub options: ScanOptions,
    pub alignment: usize,
    pub started_us: u64,
    pub finished_us: u64,
    pub modules: Vec<ModuleInfo>,
    pub regions: Vec<MemoryRegion>,
    pub requested_bytes: u64,
    pub readable_bytes: u64,
    pub pointers: u64,
    pub complete: bool,
    pub file_bytes: u64,
    pub peak_file_bytes: u64,
    pub files: Vec<storage::FileDigest>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PointerResultInfo {
    pub version: u32,
    pub identity: SnapshotIdentity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_identity: Option<SnapshotIdentity>,
    pub source_map: PathBuf,
    pub request: PointerScanRequest,
    pub report: PointerReport,
    pub files: Vec<storage::FileDigest>,
}
