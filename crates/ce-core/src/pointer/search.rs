use super::storage::{digest, read_json, write_json};
use super::{storage::*, *};
use crate::snapshot::sort::{SampleRef, sort_sample_refs_with_budget};
use std::{
    fs::File,
    io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    path::Path,
    sync::atomic::Ordering,
    time::Instant,
};

pub struct PointerResults {
    pub root: PathBuf,
    pub info: PointerResultInfo,
}
impl PointerResults {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let root = path.as_ref().canonicalize()?;
        let info: PointerResultInfo = read_json(&member(&root, "results.json")?)?;
        if info.version != POINTER_VERSION || ![4, 8].contains(&info.identity.pointer_width) {
            return Err(invalid("unsupported pointer result format"));
        }
        info.request.validate()?;
        Index::open(&member(&root, "pages.bin")?, info.report.records, 65536)?;
        Ok(Self { root, info })
    }
    pub fn verify(&self, cancel: &Cancellation) -> Result<()> {
        verify(
            &self.root,
            &self.info.files,
            &["paths.jsonl", "pages.bin"],
            cancel,
        )?;
        let mut matched = 0;
        let mut unconfirmed = 0;
        let mut previous = None;
        self.visit(cancel, |row| {
            let key = path_key(&row.path)?;
            if previous.as_ref().is_some_and(|p: &String| *p >= key) {
                return Err(invalid("pointer results are not sorted and unique"));
            }
            previous = Some(key);
            match row.status {
                PointerStatus::Matched => matched += 1,
                PointerStatus::Unconfirmed => unconfirmed += 1,
            }
            Ok(())
        })?;
        if matched != self.info.report.matched || unconfirmed != self.info.report.unconfirmed {
            return Err(invalid("pointer result statistics mismatch"));
        }
        Ok(())
    }
    fn read_row(data: &mut File, offset: u64, length: u64) -> Result<PointerMatch> {
        if length == 0
            || length > 1024 * 1024
            || offset
                .checked_add(length)
                .is_none_or(|n| n > data.metadata().map(|m| m.len()).unwrap_or(0))
        {
            return Err(invalid("pointer result row out of bounds"));
        }
        data.seek(SeekFrom::Start(offset))?;
        let mut bytes = vec![0; length as usize];
        data.read_exact(&mut bytes)?;
        let row: PointerMatch =
            serde_json::from_slice(&bytes).map_err(|e| invalid(e.to_string()))?;
        if row.path.offsets.is_empty() || row.path.offsets.len() > 64 {
            return Err(invalid("invalid pointer path depth"));
        }
        Ok(row)
    }
    pub fn page(&self, offset: u64, limit: usize) -> Result<Vec<PointerMatch>> {
        if limit > 100_000 {
            return Err(invalid("pointer page limit exceeds 100000"));
        }
        let mut index = Index::open(
            &member(&self.root, "pages.bin")?,
            self.info.report.records,
            65536,
        )?;
        let mut data = File::open(member(&self.root, "paths.jsonl")?)?;
        let mut rows = Vec::new();
        let mut bytes = 0;
        for n in offset..offset.saturating_add(limit as u64).min(index.count) {
            let (offset, len) = index.at(n)?;
            bytes += len;
            if bytes > 64 * 1024 * 1024 {
                return Err(invalid("pointer page exceeds 64 MiB"));
            }
            rows.push(Self::read_row(&mut data, offset, len)?);
        }
        Ok(rows)
    }
    pub fn visit(
        &self,
        cancel: &Cancellation,
        mut visitor: impl FnMut(PointerMatch) -> Result<()>,
    ) -> Result<()> {
        let mut index = BufReader::new(File::open(member(&self.root, "pages.bin")?)?);
        let mut data = File::open(member(&self.root, "paths.jsonl")?)?;
        let mut end = 0;
        let mut n = 0;
        while let Some((offset, length)) = read_pair(&mut index)? {
            cancel.check()?;
            if offset != end {
                return Err(invalid("non-contiguous pointer result index"));
            }
            visitor(Self::read_row(&mut data, offset, length)?)?;
            end += length;
            n += 1;
        }
        if end != data.metadata()?.len() || n != self.info.report.records {
            return Err(invalid("pointer result length mismatch"));
        }
        Ok(())
    }
    pub fn export(
        &self,
        output: &Path,
        format: &str,
        offset: u64,
        limit: Option<u64>,
        ty: Option<ValueType>,
        cancel: &Cancellation,
    ) -> Result<u64> {
        if !["jsonl", "csv", "ct"].contains(&format) {
            return Err(invalid("pointer export format must be jsonl, csv or ct"));
        }
        let parent = output
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        if parent.canonicalize()?.starts_with(&self.root) {
            return Err(invalid("export output must be outside the pointer dataset"));
        }
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        let mut written = 0;
        let mut position = 0;
        if format == "ct" && ty.is_none() {
            return Err(invalid("CT export requires a value type"));
        }
        if format == "ct" {
            writeln!(
                file,
                "<?xml version=\"1.0\" encoding=\"utf-8\"?><CheatTable CheatEngineTableVersion=\"45\"><CheatEntries>"
            )?;
        }
        if format == "csv" {
            writeln!(file, "status,root,offsets,reason")?;
        }
        self.visit(cancel, |row| {
            let selected = position >= offset && limit.is_none_or(|limit| written < limit);
            position += 1;
            if !selected {
                return Ok(());
            }
            match format {
                "ct" => {
                    let mut table = CheatTable::default();
                    let id = row.path.add_to_table(
                        &mut table,
                        &format!("Pointer {} ({:?})", position, row.status),
                        ty.unwrap(),
                        None,
                    )?;
                    table.write_entry(
                        id,
                        u32::try_from(written + 1).map_err(|_| invalid("CT record ID overflow"))?,
                        &mut file,
                    )?;
                    writeln!(file)?;
                }
                "jsonl" => {
                    serde_json::to_writer(&mut file, &row).map_err(|e| invalid(e.to_string()))?;
                    writeln!(file)?;
                }
                "csv" => {
                    let quote = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
                    writeln!(
                        file,
                        "{},{},{},{}",
                        if row.status == PointerStatus::Matched {
                            "matched"
                        } else {
                            "unconfirmed"
                        },
                        quote(&row.path.address_expr().base),
                        quote(&format!("{:?}", row.path.offsets)),
                        quote(row.reason.as_deref().unwrap_or(""))
                    )?;
                }
                _ => unreachable!(),
            }
            written += 1;
            Ok(())
        })?;
        if format == "ct" {
            writeln!(file, "</CheatEntries></CheatTable>")?;
        }
        file.as_file().sync_all()?;
        cancel.check()?;
        file.persist(output).map_err(|e| e.error)?;
        Ok(written)
    }
}

fn path_key(path: &PointerPath) -> Result<String> {
    serde_json::to_string(path).map_err(|e| invalid(e.to_string()))
}
struct Writer {
    stage: tempfile::TempDir,
    info: PointerResultInfo,
    data: BufWriter<File>,
    refs: BufWriter<File>,
    bytes: u64,
    emitted: u64,
}
impl Writer {
    fn new(map: &PointerMap, request: &PointerScanRequest) -> Result<Self> {
        let stage = stage(&request.output)?;
        let info = PointerResultInfo {
            version: POINTER_VERSION,
            identity: map.info.identity.clone(),
            source_identity: Some(map.info.identity.clone()),
            source_map: map.root.clone(),
            request: request.clone(),
            report: PointerReport {
                source_complete: map.info.complete,
                search_complete: true,
                ..Default::default()
            },
            files: Vec::new(),
        };
        Ok(Self {
            data: BufWriter::new(File::create(stage.path().join("raw.jsonl"))?),
            refs: BufWriter::new(File::create(stage.path().join("refs.bin"))?),
            stage,
            info,
            bytes: 0,
            emitted: 0,
        })
    }
    fn push(&mut self, row: &PointerMatch) -> Result<()> {
        let mut bytes = serde_json::to_vec(row).map_err(|e| invalid(e.to_string()))?;
        bytes.push(b'\n');
        if bytes.len() > 1024 * 1024 {
            return Err(invalid("pointer path metadata exceeds 1 MiB"));
        }
        SampleRef {
            key: path_key(&row.path)?,
            offset: self.bytes,
            length: bytes.len() as u64,
        }
        .write(&mut self.refs)?;
        self.data.write_all(&bytes)?;
        self.bytes += bytes.len() as u64;
        self.emitted += 1;
        Ok(())
    }
    fn full(&mut self) -> bool {
        if self
            .info
            .request
            .max_results
            .is_some_and(|limit| self.emitted >= limit)
        {
            self.info.report.truncated = true;
            self.info.report.search_complete = false;
            self.info.report.truncation_reason = Some("max-results reached".into());
            true
        } else {
            false
        }
    }
    fn finish(mut self, started: Instant, cancel: &Cancellation) -> Result<PointerResults> {
        self.data.flush()?;
        self.refs.flush()?;
        drop(self.data);
        drop(self.refs);
        sort_sample_refs_with_budget(
            &self.stage.path().join("refs.bin"),
            &self.stage.path().join("sorted.bin"),
            self.info.request.memory_budget / 4,
            cancel,
        )?;
        let mut refs = BufReader::new(File::open(self.stage.path().join("sorted.bin"))?);
        let mut data = File::open(self.stage.path().join("raw.jsonl"))?;
        let mut output = BufWriter::new(File::create(self.stage.path().join("paths.jsonl"))?);
        let mut pages = BufWriter::new(File::create(self.stage.path().join("pages.bin"))?);
        let mut previous = None;
        let mut offset = 0;
        while let Some(r) = SampleRef::read(&mut refs)? {
            cancel.check()?;
            if previous.as_ref() == Some(&r.key) {
                continue;
            }
            previous = Some(r.key);
            let row = PointerResults::read_row(&mut data, r.offset, r.length)?;
            let mut bytes = serde_json::to_vec(&row).map_err(|e| invalid(e.to_string()))?;
            bytes.push(b'\n');
            write_pair(&mut pages, (offset, bytes.len() as u64))?;
            output.write_all(&bytes)?;
            offset += bytes.len() as u64;
            self.info.report.records += 1;
            if row.status == PointerStatus::Matched {
                self.info.report.matched += 1;
            } else {
                self.info.report.unconfirmed += 1;
            }
        }
        output.flush()?;
        pages.flush()?;
        drop(output);
        drop(pages);
        drop(refs);
        drop(data);
        self.info.report.peak_file_bytes = std::fs::read_dir(self.stage.path())?
            .try_fold(0_u64, |n, entry| -> std::io::Result<u64> {
                Ok(n + entry?.metadata()?.len())
            })?
            .saturating_add(self.bytes.saturating_mul(2));
        for name in ["raw.jsonl", "refs.bin", "sorted.bin"] {
            std::fs::remove_file(self.stage.path().join(name))?;
        }
        self.info.files = ["paths.jsonl", "pages.bin"]
            .into_iter()
            .map(|name| digest(self.stage.path(), name, cancel))
            .collect::<Result<_>>()?;
        self.info.report.file_bytes = self.info.files.iter().map(|f| f.bytes).sum();
        self.info.report.elapsed_seconds = started.elapsed().as_secs_f64();
        write_json(&self.stage.path().join("results.json"), &self.info)?;
        publish(self.stage, &self.info.request.output, cancel)?;
        PointerResults::open(&self.info.request.output)
    }
}

pub fn scan_pointers(
    map: &PointerMap,
    request: &PointerScanRequest,
    cancel: &Cancellation,
    progress: &PointerProgress,
) -> Result<PointerResults> {
    request.validate()?;
    map.verify(cancel)?;
    let alignment = request.alignment.unwrap_or(map.info.alignment);
    if !alignment.is_multiple_of(map.info.alignment) {
        return Err(invalid(
            "search alignment requires a map captured at a compatible alignment",
        ));
    }
    if map.info.identity.pointer_width == 4 && request.target > u32::MAX as u64 {
        return Err(invalid("pointer target exceeds x86 address space"));
    }
    let started = Instant::now();
    let mut writer = Writer::new(map, request)?;
    let mut index = map.values(request.memory_budget / 8)?;
    let mut search = Search {
        map,
        request,
        cancel,
        progress,
        alignment,
        index: &mut index,
        writer: &mut writer,
        path: Vec::new(),
    };
    search.walk(request.target)?;
    writer.finish(started, cancel)
}
struct Search<'a> {
    map: &'a PointerMap,
    request: &'a PointerScanRequest,
    cancel: &'a Cancellation,
    progress: &'a PointerProgress,
    alignment: usize,
    index: &'a mut Index,
    writer: &'a mut Writer,
    path: Vec<(u64, i64)>,
}
impl Search<'_> {
    fn root(&self, address: u64) -> Option<PointerRoot> {
        if let Some(module) = self
            .map
            .info
            .modules
            .iter()
            .find(|m| address >= m.base && address - m.base < m.size)
        {
            if self.request.module_roots
                && (self.request.root_modules.is_empty()
                    || self
                        .request
                        .root_modules
                        .iter()
                        .any(|name| name.eq_ignore_ascii_case(&module.name)))
            {
                Some(PointerRoot::Module {
                    name: module.name.clone(),
                    rva: address - module.base,
                })
            } else {
                None
            }
        } else if self.request.absolute_roots
            && address >= self.request.absolute_start
            && address < self.request.absolute_end
        {
            Some(PointerRoot::Absolute {
                address,
                identity: self.map.info.identity.clone(),
            })
        } else {
            None
        }
    }
    fn walk(&mut self, target: u64) -> Result<()> {
        self.cancel.check()?;
        if self.writer.full() {
            return Ok(());
        }
        let low = target as i128 - self.request.max_offset as i128;
        let high = target as i128 - self.request.min_offset as i128;
        if high < 0 || low > u64::MAX as i128 {
            return Ok(());
        }
        let start = self.index.bound(low.max(0) as u64, false)?;
        let end = self.index.bound(high.min(u64::MAX as i128) as u64, true)?;
        for i in start..end {
            self.cancel.check()?;
            if self.writer.full() {
                break;
            }
            let (value, slot) = self.index.at(i)?;
            if !slot.is_multiple_of(self.alignment as u64) || self.path.iter().any(|p| p.0 == slot)
            {
                continue;
            }
            let offset = i64::try_from(target as i128 - value as i128)
                .map_err(|_| invalid("pointer offset overflow"))?;
            self.path.push((slot, offset));
            self.writer.info.report.visited += 1;
            self.progress.visited.fetch_add(1, Ordering::Relaxed);
            if let Some(root) = self.root(slot) {
                self.writer.push(&PointerMatch {
                    path: PointerPath {
                        root,
                        offsets: self.path.iter().rev().map(|p| p.1).collect(),
                    },
                    status: PointerStatus::Matched,
                    reason: None,
                })?;
                self.progress
                    .records
                    .store(self.writer.emitted, Ordering::Relaxed);
            }
            if self.path.len() < self.request.max_depth {
                self.walk(slot)?;
            }
            self.path.pop();
        }
        Ok(())
    }
}

pub fn rescan_pointers(
    previous: &PointerResults,
    map: &PointerMap,
    request: &PointerScanRequest,
    cancel: &Cancellation,
    progress: &PointerProgress,
) -> Result<PointerResults> {
    request.validate()?;
    previous.verify(cancel)?;
    map.verify(cancel)?;
    let started = Instant::now();
    let mut writer = Writer::new(map, request)?;
    let mut index = map.addresses(request.memory_budget / 8)?;
    // The paths keep their original pointer width even if an intervening source
    // is incompatible. A later rescan against the right width can confirm them.
    writer.info.identity = previous.info.identity.clone();
    // Rescanning validates existing paths; it does not redo the original search
    // with the new call's default depth, root filters or offset bounds.
    writer.info.request = PointerScanRequest {
        output: request.output.clone(),
        target: request.target,
        memory_budget: request.memory_budget,
        max_results: request.max_results,
        ..previous.info.request.clone()
    };
    // A rescan cannot restore paths omitted by an earlier truncated search.
    writer.info.report.search_complete = previous.info.report.search_complete;
    writer.info.report.truncated = previous.info.report.truncated;
    writer.info.report.truncation_reason = previous.info.report.truncation_reason.clone();
    previous.visit(cancel, |mut row| {
        if writer.full() {
            return Ok(());
        }
        writer.info.report.visited += 1;
        progress.visited.fetch_add(1, Ordering::Relaxed);
        let result = if previous.info.identity.pointer_width != map.info.identity.pointer_width {
            Err("target pointer width changed".into())
        } else {
            resolve_path(&row.path, map, &mut index)?
        };
        match result {
            Ok(address) if address != request.target => {
                writer.info.report.mismatched += 1;
                return Ok(());
            }
            Ok(_) => {
                row.status = PointerStatus::Matched;
                row.reason = None;
            }
            Err(reason) => {
                row.status = PointerStatus::Unconfirmed;
                row.reason = Some(reason);
            }
        }
        writer.push(&row)?;
        progress.records.store(writer.emitted, Ordering::Relaxed);
        Ok(())
    })?;
    writer.finish(started, cancel)
}
fn resolve_path(
    path: &PointerPath,
    map: &PointerMap,
    index: &mut Index,
) -> Result<std::result::Result<u64, String>> {
    let mut slot = match &path.root {
        PointerRoot::Module { name, rva } => {
            let modules: Vec<_> = map
                .info
                .modules
                .iter()
                .filter(|m| m.name.eq_ignore_ascii_case(name))
                .collect();
            if modules.len() != 1 || *rva >= modules[0].size {
                return Ok(Err("module missing, ambiguous or RVA outside module".into()));
            }
            let Some(address) = modules[0].base.checked_add(*rva) else {
                return Ok(Err("module address overflow".into()));
            };
            address
        }
        PointerRoot::Absolute { address, identity } => {
            if *identity != map.info.identity {
                return Ok(Err(
                    "absolute root belongs to another process identity".into()
                ));
            }
            *address
        }
    };
    for offset in &path.offsets {
        let Some(value) = index.lookup(slot)? else {
            return Ok(Err(
                "pointer slot unreadable or outside map coverage/alignment".into(),
            ));
        };
        let Some(next) = value.checked_add_signed(*offset) else {
            return Ok(Err("pointer arithmetic overflow".into()));
        };
        if map.info.identity.pointer_width == 4 && next > u32::MAX as u64 {
            return Ok(Err("pointer exceeds x86 address space".into()));
        }
        slot = next;
    }
    Ok(Ok(slot))
}
