use super::{format::*, sort};
use crate::*;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

pub struct SnapshotReader {
    pub root: PathBuf,
    pub manifest: SnapshotManifest,
}
impl SnapshotReader {
    /// Visit captured bytes in address order without hex encoding or reopening
    /// the index for each block. Validity contains one 0/1 byte per data byte.
    pub fn visit_memory_blocks(
        &self,
        index: u64,
        cancel: &Cancellation,
        mut visit: impl FnMut(&SnapshotBlock, &[u8], &[u8]) -> Result<()>,
    ) -> Result<()> {
        let frame = self.frame(index)?;
        if frame.mode != SnapshotMode::MemoryRegions {
            return Err(invalid("pointer maps require memory-regions frames"));
        }
        let mut cursor = DataCursor::new(&self.directory(index)?, frame.chunk_size)?;
        while cursor.next()? {
            cancel.check()?;
            visit(cursor.block.as_ref().unwrap(), &cursor.bytes, &cursor.flags)?;
        }
        Ok(())
    }
    pub fn open(root: impl AsRef<Path>) -> Result<Self> {
        let root = root.as_ref().canonicalize()?;
        let manifest: SnapshotManifest = read_json(&child(&root, "manifest.json")?)?;
        if !(1..=SNAPSHOT_VERSION).contains(&manifest.version)
            || ![4, 8].contains(&manifest.identity.pointer_width)
        {
            return Err(invalid("unsupported snapshot format or pointer width"));
        }
        Ok(Self { root, manifest })
    }
    pub fn frame(&self, index: u64) -> Result<SnapshotFrame> {
        let reference = self
            .manifest
            .frames
            .get(usize::try_from(index).map_err(|_| invalid("frame index overflow"))?)
            .ok_or_else(|| invalid("frame index out of range"))?;
        let dir = child(&self.root, &reference.directory)?;
        let path = child(&dir, "frame.json")?;
        if path.metadata()?.len() > MAX_JSON {
            return Err(invalid("frame metadata exceeds 16 MiB"));
        }
        if digest(&path)?.sha256 != reference.sha256 {
            return Err(invalid("frame metadata checksum mismatch"));
        }
        let mut frame: SnapshotFrame = read_json(&path)?;
        if frame.version != self.manifest.version
            || frame.index != index
            || frame.mode != self.manifest.request.mode
            || frame.sampling != self.manifest.request.sampling
            || frame.chunk_size == 0
            || frame.chunk_size > MAX_JSON as usize
        {
            return Err(invalid("invalid frame metadata"));
        }
        if frame.version < 3 {
            frame.region_query = None;
            frame.stats.region_metadata_complete = None;
            for region in &mut frame.regions {
                region.win32 = None;
                if frame.version == 1 {
                    region.copy_on_write = None;
                }
            }
        }
        Ok(frame)
    }
    pub fn verify(&self) -> Result<()> {
        self.verify_with_cancel(&Cancellation::default())
    }
    pub fn verify_with_cancel(&self, cancel: &Cancellation) -> Result<()> {
        for i in 0..self.manifest.frames.len() {
            cancel.check()?;
            let frame = self.frame(i as u64)?;
            let dir = self.directory(i as u64)?;
            let mut names = std::collections::BTreeSet::new();
            for expected in &frame.files {
                if !names.insert(expected.name.clone()) {
                    return Err(invalid("duplicate snapshot file"));
                }
                let p = child(&dir, &expected.name)?;
                let actual = digest_with_cancel(&p, cancel)?;
                if actual.bytes != expected.bytes || actual.sha256 != expected.sha256 {
                    return Err(invalid(format!(
                        "snapshot checksum/length mismatch: {}",
                        expected.name
                    )));
                }
            }
            let required: &[&str] = if frame.mode == SnapshotMode::ExactPool {
                &["pool.bin"]
            } else {
                &["blocks.jsonl", "data.bin", "valid.bin"]
            };
            for name in required {
                if !names.contains(*name) {
                    return Err(invalid(format!("missing file manifest: {name}")));
                }
            }
            if frame.sampling == SamplingMode::Rediscover && frame.mode != SnapshotMode::ExactPool
                || frame.sampling == SamplingMode::Fixed && i == 0
            {
                for name in ["selection.bin", "sources.jsonl"] {
                    if !names.contains(name) {
                        return Err(invalid("missing selection manifest"));
                    }
                }
            }
            if frame.scan.is_some() && (frame.sampling == SamplingMode::Rediscover || i == 0) {
                if !names.contains("scan-blocks.jsonl") {
                    return Err(invalid("missing scan timing manifest"));
                }
                if (frame.sampling == SamplingMode::Fixed
                    || frame.mode == SnapshotMode::CandidateWindows)
                    && !names.contains("discovery.bin")
                {
                    return Err(invalid("missing scan samples manifest"));
                }
            }
            if frame.mode == SnapshotMode::ExactPool && !names.contains("reads.jsonl") {
                return Err(invalid("missing pool timing manifest"));
            }
            let mut count = 0;
            let mut valid = 0;
            let mut matching = 0;
            visit_impl(
                &dir,
                &self.selection_directory(i as u64)?,
                &frame,
                cancel,
                true,
                |s| {
                    count += 1;
                    valid += u64::from(s.value.is_some());
                    matching += u64::from(s.matches == Some(true));
                    Ok(())
                },
            )?;
            if count != frame.stats.records
                || valid != frame.stats.valid_records
                || matching != frame.stats.matching_records
            {
                return Err(invalid("frame record statistics mismatch"));
            }
            if frame.mode != SnapshotMode::ExactPool {
                validate_blocks(&dir, &frame, cancel)?;
            }
            self.verify_region_metadata(i as u64, &frame, cancel)?;
            if let Some(scan) = &frame.scan
                && names.contains("discovery.bin")
            {
                let expected = frame
                    .stats
                    .records
                    .checked_mul(8 + scan.width as u64)
                    .ok_or_else(|| invalid("discovery length overflow"))?;
                if child(&dir, "discovery.bin")?.metadata()?.len() != expected {
                    return Err(invalid("discovery sample length mismatch"));
                }
            }
        }
        Ok(())
    }
    fn verify_region_metadata(
        &self,
        index: u64,
        frame: &SnapshotFrame,
        cancel: &Cancellation,
    ) -> Result<()> {
        if frame.version < 3 {
            return Ok(());
        }
        if frame.mode == SnapshotMode::ExactPool {
            if frame.region_query.is_some() || frame.stats.region_metadata_complete.is_some() {
                return Err(invalid("exact pools do not have region observations"));
            }
            return Ok(());
        }
        let query = frame
            .region_query
            .as_ref()
            .ok_or_else(|| invalid("missing region query metadata"))?;
        if query.started_us < frame.started_us || query.finished_us > frame.finished_us {
            return Err(invalid("region query times outside frame"));
        }
        let regions: Vec<MemoryRegion> = frame.regions.iter().map(Into::into).collect();
        let mut input = BufReader::new(File::open(
            self.selection_directory(index)?.join("selection.bin"),
        )?);
        let mut unresolved = false;
        let ranges = std::iter::from_fn(|| {
            loop {
                if let Err(error) = cancel.check() {
                    return Some(Err(error));
                }
                match Selection::read(&mut input) {
                    Ok(Some(row)) if row.address == NONE => unresolved = true,
                    Ok(Some(row)) => {
                        return Some(
                            row.start
                                .checked_add(row.length)
                                .map(|end| RegionRange {
                                    start: row.start,
                                    end,
                                })
                                .ok_or_else(|| invalid("selection range overflow")),
                        );
                    }
                    Ok(None) => return None,
                    Err(error) => return Some(Err(error)),
                }
            }
        });
        validate_region_coverage(
            &regions,
            query,
            ranges,
            self.manifest.identity.pointer_width,
        )?;
        if frame.stats.region_metadata_complete != Some(query.errors.is_empty() && !unresolved) {
            return Err(invalid("region metadata completeness mismatch"));
        }
        Ok(())
    }
    fn directory(&self, index: u64) -> Result<PathBuf> {
        let r = self
            .manifest
            .frames
            .get(index as usize)
            .ok_or_else(|| invalid("frame index out of range"))?;
        child(&self.root, &r.directory)
    }
    fn selection_directory(&self, index: u64) -> Result<PathBuf> {
        self.directory(if self.manifest.request.sampling == SamplingMode::Fixed {
            0
        } else {
            index
        })
    }
    pub fn visit(
        &self,
        index: u64,
        cancel: &Cancellation,
        visit: impl FnMut(SnapshotSample) -> Result<()>,
    ) -> Result<()> {
        visit_directory(
            &self.directory(index)?,
            &self.selection_directory(index)?,
            &self.frame(index)?,
            cancel,
            visit,
        )
    }
    pub fn read_window(
        &self,
        index: u64,
        address: u64,
        length: usize,
    ) -> Result<(Vec<u8>, Vec<u8>)> {
        if self.manifest.request.mode == SnapshotMode::ExactPool {
            return Err(invalid("exact pools have no memory windows"));
        }
        DataCursor::new(&self.directory(index)?, self.frame(index)?.chunk_size)?
            .read(address, length)
    }
    /// Return full observed regions and clipped query gaps intersecting this window.
    /// Legacy/uncollected metadata has `region_metadata_complete: None`.
    pub fn window_regions(&self, index: u64, address: u64, length: u64) -> Result<WindowRegions> {
        let end = address
            .checked_add(length)
            .ok_or_else(|| invalid("window range overflow"))?;
        if length != 0 {
            RegionRange {
                start: address,
                end,
            }
            .validate(self.manifest.identity.pointer_width)?;
        }
        window_regions_in_frame(&self.frame(index)?, address, length)
    }
    pub fn export(
        &self,
        index: u64,
        format: &str,
        writer: &mut impl Write,
        cancel: &Cancellation,
    ) -> Result<u64> {
        if !["csv", "jsonl"].contains(&format) {
            return Err(invalid("export format must be csv or jsonl"));
        }
        let frame = self.frame(index)?;
        let with_regions = frame.version >= 3 && frame.mode != SnapshotMode::ExactPool;
        if format == "csv" {
            writer.write_all(b"kind,key,address,value_type,value,bytes,valid,matches,window_start,window_length,source")?;
            if with_regions {
                writer.write_all(b",regions,region_query_errors,region_metadata_complete")?;
            }
            writer.write_all(b"\n")?;
        }
        let mut count = 0;
        let mut emit = |kind: &str, s: SnapshotSample| -> Result<()> {
            cancel.check()?;
            count += 1;
            let metadata = if with_regions {
                Some(window_regions_in_frame(
                    &frame,
                    s.window_start,
                    s.window_length,
                )?)
            } else {
                None
            };
            if format == "jsonl" {
                let mut v = serde_json::to_value(&s).map_err(json_error)?;
                v["kind"] = kind.into();
                if let Some(metadata) = &metadata {
                    let fields = serde_json::to_value(metadata).map_err(json_error)?;
                    v.as_object_mut()
                        .unwrap()
                        .extend(fields.as_object().unwrap().clone());
                }
                serde_json::to_writer(&mut *writer, &v).map_err(json_error)?;
                writer.write_all(b"\n")?;
            } else {
                let ty = serde_json::to_value(s.value_type)
                    .map_err(json_error)?
                    .as_str()
                    .unwrap()
                    .to_string();
                let mut cells = vec![
                    kind.to_string(),
                    s.key,
                    format!("0x{:016X}", s.address),
                    ty,
                    s.value.unwrap_or_default(),
                    s.bytes,
                    s.valid,
                    s.matches.map(|b| b.to_string()).unwrap_or_default(),
                    format!("0x{:016X}", s.window_start),
                    s.window_length.to_string(),
                    serde_json::to_string(&s.source).map_err(json_error)?,
                ];
                if let Some(metadata) = &metadata {
                    cells.push(serde_json::to_string(&metadata.regions).map_err(json_error)?);
                    cells.push(
                        serde_json::to_string(&metadata.region_query_errors).map_err(json_error)?,
                    );
                    cells.push(
                        serde_json::to_string(&metadata.region_metadata_complete)
                            .map_err(json_error)?,
                    );
                }
                for (i, cell) in cells.iter().enumerate() {
                    if i > 0 {
                        writer.write_all(b",")?;
                    }
                    write!(writer, "\"{}\"", cell.replace('"', "\"\""))?;
                }
                writer.write_all(b"\n")?;
            }
            Ok(())
        };
        let mode = self.manifest.request.mode;
        self.visit(index, cancel, |s| {
            emit(
                if mode == SnapshotMode::MemoryRegions {
                    "block"
                } else {
                    "sample"
                },
                s,
            )
        })?;
        if mode == SnapshotMode::CandidateWindows {
            visit_blocks(&self.directory(index)?, &self.frame(index)?, cancel, |s| {
                emit("block", s)
            })?;
        }
        Ok(count)
    }
}

fn window_regions_in_frame(
    frame: &SnapshotFrame,
    address: u64,
    length: u64,
) -> Result<WindowRegions> {
    let mut result = WindowRegions {
        regions: Vec::new(),
        region_query_errors: Vec::new(),
        region_metadata_complete: None,
    };
    let Some(query) = &frame.region_query else {
        return Ok(result);
    };
    if address == NONE && length == 0 {
        result.region_metadata_complete = Some(false);
        return Ok(result);
    }
    let end = address
        .checked_add(length)
        .ok_or_else(|| invalid("window range overflow"))?;
    let mut covered = address;
    if length != 0 {
        let first = frame
            .regions
            .partition_point(|r| r.base.saturating_add(r.size) <= address);
        for region in frame.regions[first..].iter().take_while(|r| r.base < end) {
            let high = region
                .base
                .checked_add(region.size)
                .ok_or_else(|| invalid("region overflow"))?;
            if region.base <= covered {
                covered = covered.max(high.min(end));
            }
            result.regions.push(region.clone());
        }
        for error in query
            .errors
            .iter()
            .filter(|e| e.start < end && e.end > address)
        {
            let mut error = error.clone();
            error.start = error.start.max(address);
            error.end = error.end.min(end);
            result.region_query_errors.push(error);
        }
    }
    result.region_metadata_complete = Some(covered == end && result.region_query_errors.is_empty());
    Ok(result)
}

fn pool_meta(frame: &SnapshotFrame) -> Result<&ScanMetadata> {
    let m = frame
        .scan
        .as_ref()
        .ok_or_else(|| invalid("pool has no scan metadata"))?;
    if m.width == 0
        || m.width > frame.chunk_size
        || m.value_type.width().is_some_and(|w| w != m.width)
        || m.query.mode != ScanMode::Exact
    {
        return Err(invalid("invalid pool width or predicate"));
    }
    Ok(m)
}
pub(crate) fn visit_directory(
    dir: &Path,
    selection_dir: &Path,
    frame: &SnapshotFrame,
    cancel: &Cancellation,
    visit: impl FnMut(SnapshotSample) -> Result<()>,
) -> Result<()> {
    visit_impl(dir, selection_dir, frame, cancel, false, visit)
}
fn visit_impl(
    dir: &Path,
    selection_dir: &Path,
    frame: &SnapshotFrame,
    cancel: &Cancellation,
    hash_windows: bool,
    mut visit: impl FnMut(SnapshotSample) -> Result<()>,
) -> Result<()> {
    if frame.mode == SnapshotMode::MemoryRegions {
        return visit_blocks(dir, frame, cancel, visit);
    }
    if frame.mode == SnapshotMode::ExactPool {
        let m = pool_meta(frame)?;
        let size = 8 + m.width + m.width.div_ceil(8) + 1;
        let path = child(dir, "pool.bin")?;
        if path.metadata()?.len() % size as u64 != 0 {
            return Err(invalid("truncated pool record"));
        }
        let mut input = BufReader::new(File::open(path)?);
        let mut record = vec![0; size];
        let mut previous = None;
        let discovery_path = selection_dir.join("discovery.bin");
        let mut discovery = if discovery_path.exists() {
            Some(BufReader::new(File::open(child(
                selection_dir,
                "discovery.bin",
            )?)?))
        } else {
            None
        };
        loop {
            cancel.check()?;
            if input.read(&mut record[..1])? == 0 {
                break;
            }
            input.read_exact(&mut record[1..])?;
            let address = u64::from_le_bytes(record[..8].try_into().unwrap());
            if previous.is_some_and(|p| address <= p)
                || address.checked_add(m.width as u64).is_none()
            {
                return Err(invalid("invalid pool address order"));
            }
            previous = Some(address);
            let data = &record[8..8 + m.width];
            let valid = expand(&record[8 + m.width..size - 1], m.width)?;
            let all = valid.iter().all(|v| *v != 0);
            let matches = match record[size - 1] {
                0 if !all => None,
                1 if all => Some(false),
                2 if all => Some(true),
                _ => return Err(invalid("invalid pool match/validity flag")),
            };
            let mut source = serde_json::json!({"kind":"scan","sampled_us":if frame.sampling==SamplingMode::Rediscover{m.finished_us}else{frame.finished_us}});
            if let Some(r) = &mut discovery {
                let mut old = vec![0; 8 + m.width];
                r.read_exact(&mut old)?;
                if old[..8] != record[..8] {
                    return Err(invalid("seed sample address mismatch"));
                }
                source["discovery_bytes"] = hex_bytes(&old[8..]).into();
                source["discovery_started_us"] = m.started_us.into();
                source["discovery_finished_us"] = m.finished_us.into();
            }
            visit(SnapshotSample {
                key: format!("address:{address:016X}:{:02}", type_code(m.value_type)),
                address,
                value_type: m.value_type,
                bytes: hex_bytes(data),
                valid: hex_bytes(&valid),
                value: all.then(|| m.value_type.format(data)),
                matches,
                source,
                window_start: address,
                window_length: m.width as u64,
                window_sha256: None,
                window_validity_sha256: None,
            })?;
        }
        return Ok(());
    }
    let mut index = BufReader::new(File::open(child(selection_dir, "selection.bin")?)?);
    let mut sources = BufReader::new(File::open(child(selection_dir, "sources.jsonl")?)?);
    let mut discovery = if frame.scan.is_some() {
        Some(BufReader::new(File::open(child(
            selection_dir,
            "discovery.bin",
        )?)?))
    } else {
        None
    };
    let mut cursor = DataCursor::new(dir, frame.chunk_size)?;
    let mut window_cursor = if hash_windows {
        Some(DataCursor::new(dir, frame.chunk_size)?)
    } else {
        None
    };
    let mut previous = None;
    while let Some(row) = Selection::read(&mut index)? {
        cancel.check()?;
        if previous.is_some_and(|p| row < p)
            || row.width == 0
            || row.width > frame.chunk_size as u64
        {
            return Err(invalid("invalid selection order or width"));
        }
        previous = Some(row);
        let ty = code_type(row.ty)?;
        if ty.width().is_some_and(|w| w as u64 != row.width) {
            return Err(invalid("selection type/width mismatch"));
        }
        let (key, mut source) = if row.source == NONE {
            (
                format!("address:{:016X}:{:02}", row.address, row.ty),
                serde_json::json!({"kind":"scan"}),
            )
        } else {
            sources.seek(SeekFrom::Start(row.source))?;
            let text =
                sort::line(&mut sources)?.ok_or_else(|| invalid("source offset out of range"))?;
            let s: SourceRow = serde_json::from_str(&text).map_err(json_error)?;
            (s.key.clone(), serde_json::to_value(s).map_err(json_error)?)
        };
        if let Some(input) = &mut discovery {
            let mut original = vec![0; 8 + row.width as usize];
            input.read_exact(&mut original)?;
            if original[..8] != row.address.to_le_bytes() {
                return Err(invalid("seed sample address mismatch"));
            }
            let scan = frame.scan.as_ref().unwrap();
            source["discovery_bytes"] = hex_bytes(&original[8..]).into();
            source["discovery_started_us"] = scan.started_us.into();
            source["discovery_finished_us"] = scan.finished_us.into();
        }
        let (bytes, valid) = if row.address == NONE {
            if row.length != 0 {
                return Err(invalid("invalid unresolved window"));
            }
            (vec![0; row.width as usize], vec![0; row.width as usize])
        } else {
            let end = row
                .start
                .checked_add(row.length)
                .ok_or_else(|| invalid("window overflow"))?;
            if row.address < row.start || row.address.checked_add(row.width).is_none_or(|a| a > end)
            {
                return Err(invalid("value outside window"));
            }
            cursor.read(row.address, row.width as usize)?
        };
        let mut window_sha256 = None;
        let mut window_validity_sha256 = None;
        if let Some(c) = &mut window_cursor
            && row.address != NONE
        {
            let mut hasher = Sha256::new();
            let mut validity_hasher = Sha256::new();
            let mut offset = 0;
            while offset < row.length {
                cancel.check()?;
                let n = (row.length - offset).min(frame.chunk_size as u64) as usize;
                let (b, v) = c.read(row.start + offset, n)?;
                hasher.update(&b);
                validity_hasher.update(&v);
                offset += n as u64;
            }
            window_sha256 = Some(hex_bytes(&hasher.finalize()));
            window_validity_sha256 = Some(hex_bytes(&validity_hasher.finalize()));
        }
        let all = valid.iter().all(|v| *v != 0);
        visit(SnapshotSample {
            key,
            address: row.address,
            value_type: ty,
            value: all.then(|| ty.format(&bytes)),
            bytes: hex_bytes(&bytes),
            valid: hex_bytes(&valid),
            matches: None,
            source,
            window_start: row.start,
            window_length: row.length,
            window_sha256,
            window_validity_sha256,
        })?;
    }
    Ok(())
}
fn expand(mask: &[u8], length: usize) -> Result<Vec<u8>> {
    if mask.len() != length.div_ceil(8)
        || !length.is_multiple_of(8) && mask.last().is_some_and(|b| b >> (length % 8) != 0)
    {
        return Err(invalid("invalid validity bitmap"));
    }
    Ok((0..length)
        .map(|i| u8::from(mask[i / 8] & (1 << (i % 8)) != 0))
        .collect())
}
struct DataCursor {
    index: BufReader<File>,
    data: File,
    valid: File,
    block: Option<SnapshotBlock>,
    bytes: Vec<u8>,
    flags: Vec<u8>,
    chunk: usize,
}
impl DataCursor {
    fn new(dir: &Path, chunk: usize) -> Result<Self> {
        if chunk == 0 || chunk > MAX_JSON as usize {
            return Err(invalid("invalid chunk size"));
        }
        Ok(Self {
            index: BufReader::new(File::open(child(dir, "blocks.jsonl")?)?),
            data: File::open(child(dir, "data.bin")?)?,
            valid: File::open(child(dir, "valid.bin")?)?,
            block: None,
            bytes: Vec::new(),
            flags: Vec::new(),
            chunk,
        })
    }
    fn next(&mut self) -> Result<bool> {
        let Some(text) = sort::line(&mut self.index)? else {
            self.block = None;
            return Ok(false);
        };
        let b: SnapshotBlock = serde_json::from_str(&text).map_err(json_error)?;
        if b.length == 0
            || b.length > self.chunk as u64
            || b.base.checked_add(b.length).is_none()
            || b.data_offset
                .checked_add(b.length)
                .is_none_or(|end| end > self.data.metadata().map(|m| m.len()).unwrap_or(0))
            || b.valid_offset
                .checked_add(b.length.div_ceil(8))
                .is_none_or(|end| end > self.valid.metadata().map(|m| m.len()).unwrap_or(0))
        {
            return Err(invalid("block bounds outside data files"));
        }
        if self
            .block
            .as_ref()
            .is_some_and(|p| b.base < p.base + p.length)
        {
            return Err(invalid("overlapping or unsorted blocks"));
        }
        self.bytes.resize(b.length as usize, 0);
        let mut mask = vec![0; b.length.div_ceil(8) as usize];
        self.data.seek(SeekFrom::Start(b.data_offset))?;
        self.data.read_exact(&mut self.bytes)?;
        self.valid.seek(SeekFrom::Start(b.valid_offset))?;
        self.valid.read_exact(&mut mask)?;
        self.flags = expand(&mask, b.length as usize)?;
        self.block = Some(b);
        Ok(true)
    }
    fn read(&mut self, address: u64, length: usize) -> Result<(Vec<u8>, Vec<u8>)> {
        if length > MAX_JSON as usize || address.checked_add(length as u64).is_none() {
            return Err(invalid("window read exceeds bounds or 16 MiB"));
        }
        if self.block.as_ref().is_some_and(|b| address < b.base) {
            self.index.seek(SeekFrom::Start(0))?;
            self.block = None;
        }
        let mut data = vec![0; length];
        let mut valid = vec![0; length];
        let mut copied = 0;
        while copied < length {
            let addr = address + copied as u64;
            while self
                .block
                .as_ref()
                .is_none_or(|b| addr >= b.base + b.length)
            {
                if !self.next()? {
                    return Err(invalid("address outside captured blocks"));
                }
            }
            let b = self.block.as_ref().unwrap();
            if addr < b.base {
                return Err(invalid("address in uncaptured gap"));
            }
            let offset = (addr - b.base) as usize;
            let n = (length - copied).min(self.bytes.len() - offset);
            data[copied..copied + n].copy_from_slice(&self.bytes[offset..offset + n]);
            valid[copied..copied + n].copy_from_slice(&self.flags[offset..offset + n]);
            copied += n;
        }
        Ok((data, valid))
    }
}
fn visit_blocks(
    dir: &Path,
    frame: &SnapshotFrame,
    cancel: &Cancellation,
    mut visit: impl FnMut(SnapshotSample) -> Result<()>,
) -> Result<()> {
    let mut cursor = DataCursor::new(dir, frame.chunk_size)?;
    while cursor.next()? {
        cancel.check()?;
        let b = cursor.block.as_ref().unwrap();
        let all = cursor.flags.iter().all(|v| *v != 0);
        visit(SnapshotSample {
            key: format!("block:{:016X}", b.base),
            address: b.base,
            value_type: ValueType::Bytes,
            bytes: hex_bytes(&cursor.bytes),
            valid: hex_bytes(&cursor.flags),
            value: all.then(|| hex_bytes(&cursor.bytes)),
            matches: None,
            source: serde_json::to_value(b).map_err(json_error)?,
            window_start: b.base,
            window_length: b.length,
            window_sha256: None,
            window_validity_sha256: None,
        })?;
    }
    Ok(())
}
fn validate_blocks(dir: &Path, frame: &SnapshotFrame, cancel: &Cancellation) -> Result<()> {
    let mut cursor = DataCursor::new(dir, frame.chunk_size)?;
    let mut length = 0;
    let mut mask_length = 0;
    let mut readable = 0;
    while cursor.next()? {
        cancel.check()?;
        let b = cursor.block.as_ref().unwrap();
        if b.data_offset != length || b.valid_offset != mask_length {
            return Err(invalid("non-contiguous file offsets"));
        }
        length += b.length;
        mask_length += b.length.div_ceil(8);
        readable += cursor.flags.iter().map(|v| u64::from(*v != 0)).sum::<u64>();
    }
    if length != cursor.data.metadata()?.len()
        || mask_length != cursor.valid.metadata()?.len()
        || length != frame.stats.requested_bytes
        || readable != frame.stats.readable_bytes
    {
        return Err(invalid("block byte statistics mismatch"));
    }
    Ok(())
}

#[derive(Debug, Default, serde::Serialize)]
pub struct SnapshotDiffStats {
    /// Pool/window statistics count records; region statistics count byte addresses.
    pub unit: String,
    pub added: u64,
    pub removed: u64,
    pub unconfirmed: u64,
    pub changed: u64,
    pub unchanged: u64,
    pub same_process: bool,
}

fn sample_values_differ(a: &SnapshotSample, b: &SnapshotSample) -> bool {
    // Invalid payload bytes are placeholders, not observed numerical zeroes.
    (a.bytes.len() != b.bytes.len() && a.value.is_some() && b.value.is_some())
        || a.bytes
            .as_bytes()
            .as_chunks::<2>()
            .0
            .iter()
            .zip(b.bytes.as_bytes().as_chunks::<2>().0)
            .zip(a.valid.as_bytes().as_chunks::<2>().0)
            .zip(b.valid.as_bytes().as_chunks::<2>().0)
            .any(|(((a, b), av), bv)| av == b"01" && bv == b"01" && a != b)
}

struct SampleWriter {
    data: BufWriter<File>,
    position: u64,
}
impl Write for SampleWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let written = self.data.write(bytes)?;
        self.position += written as u64;
        Ok(written)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.data.flush()
    }
}

struct SortedSamples {
    index: BufReader<File>,
    data: BufReader<File>,
    size: u64,
    last: Option<String>,
}
impl SortedSamples {
    fn open(directory: &Path, name: &str) -> Result<Self> {
        let data = File::open(directory.join(format!("{name}.samples")))?;
        Ok(Self {
            size: data.metadata()?.len(),
            data: BufReader::new(data),
            index: BufReader::new(File::open(directory.join(name))?),
            last: None,
        })
    }
    fn next(&mut self) -> Result<Option<SnapshotSample>> {
        let Some(row) = sort::SampleRef::read(&mut self.index)? else {
            return Ok(None);
        };
        if self.last.as_ref() == Some(&row.key) {
            return Err(invalid("diff requires unique source IDs"));
        }
        if row.length == 0
            || row
                .offset
                .checked_add(row.length)
                .is_none_or(|end| end > self.size)
        {
            return Err(invalid("diff sample outside spool bounds"));
        }
        self.data.seek(SeekFrom::Start(row.offset))?;
        // Length framing bounds the parser without applying a metadata-only
        // JSONL limit to the sample's expanded bytes and formatted value.
        let sample: SnapshotSample =
            serde_json::from_reader((&mut self.data).take(row.length)).map_err(json_error)?;
        if sample.key != row.key {
            return Err(invalid("diff sample key mismatch"));
        }
        self.last = Some(row.key);
        Ok(Some(sample))
    }
}

#[derive(serde::Serialize)]
struct SampleChange<'a> {
    kind: &'static str,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    changes: Vec<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    before: Option<&'a SnapshotSample>,
    #[serde(skip_serializing_if = "Option::is_none")]
    after: Option<&'a SnapshotSample>,
}

pub fn diff_snapshots(
    left: &SnapshotReader,
    left_frame: u64,
    right: &SnapshotReader,
    right_frame: u64,
    writer: &mut impl Write,
    cancel: &Cancellation,
) -> Result<SnapshotDiffStats> {
    left.verify_with_cancel(cancel)?;
    right.verify_with_cancel(cancel)?;
    let lm = left.frame(left_frame)?;
    let rm = right.frame(right_frame)?;
    if lm.mode != rm.mode {
        return Err(invalid("diff modes must match"));
    }
    if lm.mode == SnapshotMode::MemoryRegions {
        return diff_regions(left, left_frame, right, right_frame, writer, cancel);
    }
    let temp = tempfile::tempdir()?;
    for (name, reader, index, meta) in [
        ("left", left, left_frame, &lm),
        ("right", right, right_frame, &rm),
    ] {
        let input = temp.path().join(format!("{name}.index"));
        let mut index_writer = BufWriter::new(File::create(&input)?);
        let mut w = SampleWriter {
            data: BufWriter::new(File::create(temp.path().join(format!("{name}.samples")))?),
            position: 0,
        };
        visit_impl(
            &reader.directory(index)?,
            &reader.selection_directory(index)?,
            meta,
            cancel,
            true,
            |s| {
                let offset = w.position;
                serde_json::to_writer(&mut w, &s).map_err(json_error)?;
                sort::SampleRef {
                    key: s.key,
                    offset,
                    length: w.position - offset,
                }
                .write(&mut index_writer)
            },
        )?;
        w.flush()?;
        index_writer.flush()?;
        drop(w);
        drop(index_writer);
        sort::sort_sample_refs(&input, &temp.path().join(name), cancel)?;
    }
    let mut l = SortedSamples::open(temp.path(), "left")?;
    let mut r = SortedSamples::open(temp.path(), "right")?;
    let mut a = l.next()?;
    let mut b = r.next()?;
    let mut stats = SnapshotDiffStats {
        unit: "records".into(),
        same_process: left.manifest.identity == right.manifest.identity,
        ..Default::default()
    };
    while a.is_some() || b.is_some() {
        cancel.check()?;
        let ordering = match (&a, &b) {
            (Some(a), Some(b)) => a.key.cmp(&b.key),
            (Some(_), None) => std::cmp::Ordering::Less,
            _ => std::cmp::Ordering::Greater,
        };
        let event = match ordering {
            std::cmp::Ordering::Less => {
                let kind = if rm.stats.discovery_complete {
                    stats.removed += 1;
                    "removed"
                } else {
                    stats.unconfirmed += 1;
                    "unconfirmed"
                };
                Some(SampleChange {
                    kind,
                    changes: Vec::new(),
                    before: a.as_ref(),
                    after: None,
                })
            }
            std::cmp::Ordering::Greater => {
                let kind = if lm.stats.discovery_complete {
                    stats.added += 1;
                    "added"
                } else {
                    stats.unconfirmed += 1;
                    "newly-observed"
                };
                Some(SampleChange {
                    kind,
                    changes: Vec::new(),
                    before: None,
                    after: b.as_ref(),
                })
            }
            std::cmp::Ordering::Equal => {
                let old = a.as_ref().unwrap();
                let new = b.as_ref().unwrap();
                let mut changes = Vec::new();
                if old.address != new.address {
                    changes.push("address");
                }
                if sample_values_differ(old, new) {
                    changes.push("value");
                }
                if old.valid != new.valid
                    || old.window_validity_sha256 != new.window_validity_sha256
                {
                    changes.push("validity");
                }
                if old.matches != new.matches {
                    changes.push("match");
                }
                if old.window_length != new.window_length || old.window_sha256 != new.window_sha256
                {
                    changes.push("window");
                }
                if old.value_type != new.value_type {
                    changes.push("type");
                }
                if changes.is_empty() {
                    stats.unchanged += 1;
                    None
                } else {
                    stats.changed += 1;
                    Some(SampleChange {
                        kind: "changed",
                        changes,
                        before: Some(old),
                        after: Some(new),
                    })
                }
            }
        };
        if let Some(event) = event {
            serde_json::to_writer(&mut *writer, &event).map_err(json_error)?;
            writer.write_all(b"\n")?;
        }
        // Emit by reference, then release consumed payloads before loading more.
        if ordering != std::cmp::Ordering::Greater {
            drop(a.take());
            a = l.next()?;
        }
        if ordering != std::cmp::Ordering::Less {
            drop(b.take());
            b = r.next()?;
        }
    }
    Ok(stats)
}

fn region_sample(
    block: &SnapshotBlock,
    offset: usize,
    data: &[u8],
    valid: &[u8],
) -> Result<SnapshotSample> {
    let address = block.base + offset as u64;
    Ok(SnapshotSample {
        key: format!("block:{address:016X}"),
        address,
        value_type: ValueType::Bytes,
        bytes: hex_bytes(data),
        valid: hex_bytes(valid),
        value: valid.iter().all(|b| *b != 0).then(|| hex_bytes(data)),
        matches: None,
        source: serde_json::to_value(block).map_err(json_error)?,
        window_start: address,
        window_length: data.len() as u64,
        window_sha256: None,
        window_validity_sha256: None,
    })
}

fn diff_regions(
    left: &SnapshotReader,
    li: u64,
    right: &SnapshotReader,
    ri: u64,
    writer: &mut impl Write,
    cancel: &Cancellation,
) -> Result<SnapshotDiffStats> {
    let lm = left.frame(li)?;
    let rm = right.frame(ri)?;
    let mut l = DataCursor::new(&left.directory(li)?, lm.chunk_size)?;
    let mut r = DataCursor::new(&right.directory(ri)?, rm.chunk_size)?;
    l.next()?;
    r.next()?;
    let (mut lo, mut ro) = (0, 0);
    let mut stats = SnapshotDiffStats {
        unit: "bytes".into(),
        same_process: left.manifest.identity == right.manifest.identity,
        ..Default::default()
    };
    while l.block.is_some() || r.block.is_some() {
        cancel.check()?;
        let la = l.block.as_ref().map(|b| b.base + lo as u64);
        let ra = r.block.as_ref().map(|b| b.base + ro as u64);
        // Limit normalized output spans independently of either physical block size.
        let cap = 1024 * 1024;
        let event = match (la, ra) {
            (Some(a), Some(b)) if a == b => {
                let n = (l.bytes.len() - lo).min(r.bytes.len() - ro).min(cap);
                let mut value_changed = false;
                let mut validity_changed = false;
                let mut changed = 0;
                for i in 0..n {
                    let validity = l.flags[lo + i] != r.flags[ro + i];
                    let value = l.flags[lo + i] != 0
                        && r.flags[ro + i] != 0
                        && l.bytes[lo + i] != r.bytes[ro + i];
                    changed += u64::from(validity || value);
                    value_changed |= value;
                    validity_changed |= validity;
                }
                stats.changed += changed;
                stats.unchanged += n as u64 - changed;
                let event = if changed != 0 {
                    let mut changes = Vec::new();
                    if value_changed {
                        changes.push("value");
                    }
                    if validity_changed {
                        changes.push("validity");
                    }
                    Some(
                        serde_json::json!({"kind":"changed","changes":changes,"changed_bytes":changed,
                        "before":region_sample(l.block.as_ref().unwrap(),lo,&l.bytes[lo..lo+n],&l.flags[lo..lo+n])?,
                        "after":region_sample(r.block.as_ref().unwrap(),ro,&r.bytes[ro..ro+n],&r.flags[ro..ro+n])?}),
                    )
                } else {
                    None
                };
                lo += n;
                ro += n;
                event
            }
            (Some(a), b) if b.is_none_or(|b| a < b) => {
                let gap = b.map_or(u64::MAX, |b| b - a);
                let n = (l.bytes.len() - lo)
                    .min(cap)
                    .min(gap.min(usize::MAX as u64) as usize);
                let kind = if rm.stats.discovery_complete {
                    stats.removed += n as u64;
                    "removed"
                } else {
                    stats.unconfirmed += n as u64;
                    "unconfirmed"
                };
                let event = serde_json::json!({"kind":kind,"before":region_sample(l.block.as_ref().unwrap(),lo,&l.bytes[lo..lo+n],&l.flags[lo..lo+n])?});
                lo += n;
                Some(event)
            }
            (a, Some(b)) => {
                let gap = a.map_or(u64::MAX, |a| a - b);
                let n = (r.bytes.len() - ro)
                    .min(cap)
                    .min(gap.min(usize::MAX as u64) as usize);
                let kind = if lm.stats.discovery_complete {
                    stats.added += n as u64;
                    "added"
                } else {
                    stats.unconfirmed += n as u64;
                    "newly-observed"
                };
                let event = serde_json::json!({"kind":kind,"after":region_sample(r.block.as_ref().unwrap(),ro,&r.bytes[ro..ro+n],&r.flags[ro..ro+n])?});
                ro += n;
                Some(event)
            }
            _ => unreachable!(),
        };
        if let Some(event) = event {
            serde_json::to_writer(&mut *writer, &event).map_err(json_error)?;
            writer.write_all(b"\n")?;
        }
        if l.block.is_some() && lo == l.bytes.len() {
            l.next()?;
            lo = 0;
        }
        if r.block.is_some() && ro == r.bytes.len() {
            r.next()?;
            ro = 0;
        }
    }
    Ok(stats)
}

#[cfg(test)]
mod diff_spool_tests {
    use super::*;

    #[test]
    fn sample_spool_rejects_bad_bounds_keys_and_duplicate_ids() {
        let temp = tempfile::tempdir().unwrap();
        let payload = br#"{"key":"a","address":"0x1000","value_type":"u8","bytes":"01","valid":"01","value":"1","matches":null,"source":{},"window_start":"0x1000","window_length":1,"window_validity_sha256":null}"#;
        std::fs::write(temp.path().join("test.samples"), payload).unwrap();
        let length = payload.len() as u64;
        for (key, offset, size) in [
            ("a", 0, 0),
            ("a", 0, length + 1),
            ("a", u64::MAX, 1),
            ("a", 0, length - 1),
            ("wrong-key", 0, length),
        ] {
            let mut index = File::create(temp.path().join("test")).unwrap();
            sort::SampleRef {
                key: key.into(),
                offset,
                length: size,
            }
            .write(&mut index)
            .unwrap();
            drop(index);
            assert!(
                SortedSamples::open(temp.path(), "test")
                    .unwrap()
                    .next()
                    .is_err()
            );
        }
        let mut index = File::create(temp.path().join("test")).unwrap();
        for _ in 0..2 {
            sort::SampleRef {
                key: "a".into(),
                offset: 0,
                length,
            }
            .write(&mut index)
            .unwrap();
        }
        drop(index);
        let mut sorted = SortedSamples::open(temp.path(), "test").unwrap();
        assert_eq!(sorted.next().unwrap().unwrap().bytes, "01");
        assert!(
            sorted
                .next()
                .unwrap_err()
                .to_string()
                .contains("unique source IDs")
        );
    }
}
