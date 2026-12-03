use super::storage::{digest, read_json, write_json};
use super::{storage::*, *};
use std::{
    fs::File,
    io::{BufReader, BufWriter, Write},
    path::Path,
    sync::atomic::Ordering,
};

pub struct PointerMap {
    pub root: PathBuf,
    pub info: PointerMapInfo,
}
impl PointerMap {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let root = path.as_ref().canonicalize()?;
        let info: PointerMapInfo = read_json(&member(&root, "map.json")?)?;
        if info.version != POINTER_VERSION
            || ![4, 8].contains(&info.identity.pointer_width)
            || info.alignment == 0
        {
            return Err(invalid("unsupported pointer map format"));
        }
        for name in ["addresses.bin", "values.bin"] {
            Index::open(&member(&root, name)?, info.pointers, 65536)?;
        }
        Ok(Self { root, info })
    }
    pub fn verify(&self, cancel: &Cancellation) -> Result<()> {
        verify(
            &self.root,
            &self.info.files,
            &["addresses.bin", "values.bin"],
            cancel,
        )?;
        for name in ["addresses.bin", "values.bin"] {
            let mut r = BufReader::new(File::open(member(&self.root, name)?)?);
            let mut previous = None;
            let mut count = 0;
            while let Some(row) = read_pair(&mut r)? {
                if count % 4096 == 0 {
                    cancel.check()?;
                }
                if previous.is_some_and(|p: (u64, u64)| {
                    row <= p || name == "addresses.bin" && row.0 == p.0
                }) {
                    return Err(invalid("unsorted or duplicate pointer index"));
                }
                previous = Some(row);
                count += 1;
            }
            if count != self.info.pointers {
                return Err(invalid("pointer count mismatch"));
            }
        }
        Ok(())
    }
    pub(crate) fn values(&self, budget: usize) -> Result<Index> {
        Index::open(
            &member(&self.root, "values.bin")?,
            self.info.pointers,
            budget,
        )
    }
    pub(crate) fn addresses(&self, budget: usize) -> Result<Index> {
        Index::open(
            &member(&self.root, "addresses.bin")?,
            self.info.pointers,
            budget,
        )
    }

    pub fn capture(
        memory: &dyn MemoryAccess,
        request: &PointerMapRequest,
        cancel: &Cancellation,
        progress: &PointerProgress,
    ) -> Result<Self> {
        let started = unix_micros();
        validate(request, memory.pointer_width())?;
        cancel.check()?;
        let identity = SnapshotIdentity {
            pid: memory.pid(),
            creation_time: memory.creation_time()?,
            pointer_width: memory.pointer_width(),
        };
        let modules = memory.modules()?;
        let mut regions = memory.regions()?;
        regions.sort_by_key(|r| r.base);
        let o = &request.options;
        let (mut start, mut end) = (o.start, o.end);
        if let Some(name) = &o.module {
            let matches: Vec<_> = modules
                .iter()
                .filter(|m| m.name.eq_ignore_ascii_case(name))
                .collect();
            if matches.len() != 1 {
                return Err(invalid("pointer map module is missing or ambiguous"));
            }
            start = start.max(matches[0].base);
            end = end.min(matches[0].base.saturating_add(matches[0].size));
        }
        let mut selected = Vec::new();
        for mut r in regions {
            if !r.readable
                || o.writable.is_some_and(|v| v != r.writable)
                || o.executable.is_some_and(|v| v != r.executable)
                || o.copy_on_write.is_some_and(|v| r.copy_on_write != Some(v))
                || o.kind.is_some_and(|v| v != r.kind)
            {
                continue;
            }
            let low = start.max(r.base);
            let high = end.min(r.base.saturating_add(r.size));
            if low >= high {
                continue;
            }
            r.base = low;
            r.size = high - low;
            selected.push(r);
        }
        let info = PointerMapInfo {
            version: POINTER_VERSION,
            identity,
            source: serde_json::json!({"kind":"live"}),
            alignment: o.alignment.unwrap_or(memory.pointer_width()),
            options: o.clone(),
            started_us: started,
            finished_us: 0,
            modules,
            regions: selected,
            requested_bytes: 0,
            readable_bytes: 0,
            pointers: 0,
            complete: true,
            file_bytes: 0,
            peak_file_bytes: 0,
            files: Vec::new(),
        };
        let mut builder = Builder::new(request, info)?;
        let ranges: Vec<_> = builder
            .info
            .regions
            .iter()
            .map(|r| (r.base, r.size))
            .collect();
        for (base, size) in ranges {
            let mut offset = 0;
            while offset < size {
                cancel.check()?;
                let len = (size - offset).min(o.chunk_size as u64) as usize;
                let mut data = vec![0; len];
                let mut valid = vec![0; len];
                let readable = read_valid(memory, base + offset, &mut data, &mut valid, cancel)?;
                builder.info.requested_bytes += len as u64;
                builder.info.readable_bytes += readable;
                builder.feed(base + offset, &data, &valid, cancel)?;
                offset += len as u64;
                progress.bytes.fetch_add(len as u64, Ordering::Relaxed);
                progress
                    .records
                    .store(builder.info.pointers, Ordering::Relaxed);
            }
        }
        if !memory.is_alive() {
            return Err(Error::ProcessExited);
        }
        builder.finish(cancel)
    }
    pub fn from_snapshot(
        reader: &SnapshotReader,
        frame: u64,
        request: &PointerMapRequest,
        cancel: &Cancellation,
        progress: &PointerProgress,
    ) -> Result<Self> {
        validate(request, reader.manifest.identity.pointer_width)?;
        // Verify the immutable source before publishing a derived dataset.
        reader.verify_with_cancel(cancel)?;
        let f = reader.frame(frame)?;
        if f.mode != SnapshotMode::MemoryRegions {
            return Err(invalid("pointer maps require memory-regions frames"));
        }
        let modules = f
            .modules
            .iter()
            .map(|m| ModuleInfo {
                name: m.name.clone(),
                base: m.base,
                size: m.size,
            })
            .collect();
        let regions = f
            .regions
            .iter()
            .map(|r| MemoryRegion {
                base: r.base,
                size: r.size,
                readable: r.readable,
                writable: r.writable,
                executable: r.executable,
                copy_on_write: r.copy_on_write,
                kind: r.kind,
                win32: r.win32,
            })
            .collect();
        let info = PointerMapInfo {
            version: POINTER_VERSION,
            identity: reader.manifest.identity.clone(),
            source: serde_json::json!({"kind":"snapshot", "directory":reader.root,"frame":frame}),
            alignment: request
                .options
                .alignment
                .unwrap_or(reader.manifest.identity.pointer_width),
            options: request.options.clone(),
            started_us: f.started_us,
            finished_us: f.finished_us,
            modules,
            regions,
            requested_bytes: 0,
            readable_bytes: 0,
            pointers: 0,
            complete: f.stats.capture_complete
                && f.stats.discovery_complete
                && f.stats.region_metadata_complete != Some(false),
            file_bytes: 0,
            peak_file_bytes: 0,
            files: Vec::new(),
        };
        let mut builder = Builder::new(request, info)?;
        let o = &request.options;
        let module = o
            .module
            .as_ref()
            .map(|name| {
                let matches: Vec<_> = builder
                    .info
                    .modules
                    .iter()
                    .filter(|m| m.name.eq_ignore_ascii_case(name))
                    .collect();
                if matches.len() != 1 {
                    Err(invalid("snapshot module is missing or ambiguous"))
                } else {
                    Ok((
                        matches[0].base,
                        matches[0].base.saturating_add(matches[0].size),
                    ))
                }
            })
            .transpose()?;
        let regions = builder.info.regions.clone();
        reader.visit_memory_blocks(frame, cancel, |block, data, valid| {
            // Intersect blocks with original protection metadata; unknown CoW
            // never satisfies an explicit true/false filter in V1 snapshots.
            for region in &regions {
                if !region.readable
                    || o.writable.is_some_and(|v| v != region.writable)
                    || o.executable.is_some_and(|v| v != region.executable)
                    || o.copy_on_write
                        .is_some_and(|v| region.copy_on_write != Some(v))
                    || o.kind.is_some_and(|v| v != region.kind)
                {
                    continue;
                }
                let low = block
                    .base
                    .max(region.base)
                    .max(o.start)
                    .max(module.map_or(0, |m| m.0));
                let high = (block.base + block.length)
                    .min(region.base.saturating_add(region.size))
                    .min(o.end)
                    .min(module.map_or(u64::MAX, |m| m.1));
                if low >= high {
                    continue;
                }
                let range = (low - block.base) as usize..(high - block.base) as usize;
                let bytes = &data[range.clone()];
                let flags = &valid[range];
                builder.info.requested_bytes += bytes.len() as u64;
                builder.info.readable_bytes += flags.iter().filter(|&&v| v != 0).count() as u64;
                builder.feed(low, bytes, flags, cancel)?;
                progress
                    .bytes
                    .fetch_add(bytes.len() as u64, Ordering::Relaxed);
                progress
                    .records
                    .store(builder.info.pointers, Ordering::Relaxed);
            }
            Ok(())
        })?;
        builder.finish(cancel)
    }
}
fn validate(r: &PointerMapRequest, width: usize) -> Result<()> {
    let o = &r.options;
    if ![4, 8].contains(&width)
        || o.workers == 0
        || o.workers > 4
        || o.memory_budget < 32 * 1024 * 1024
        || o.chunk_size < width
        || o.chunk_size > 16 * 1024 * 1024
        || o.chunk_size > o.memory_budget / 16
        || o.alignment == Some(0)
        || o.start >= o.end
    {
        return Err(invalid(
            "invalid pointer map width, workers (1..4), budget, chunk, alignment or range",
        ));
    }
    AddressSuffix::parse(o.address_suffix.as_deref())?;
    Ok(())
}
struct Builder {
    stage: tempfile::TempDir,
    output: PathBuf,
    info: PointerMapInfo,
    addresses: BufWriter<File>,
    values: BufWriter<File>,
    tail: Vec<u8>,
    flags: Vec<u8>,
    tail_base: u64,
    end: Option<u64>,
    suffix: Option<AddressSuffix>,
}
impl Builder {
    fn new(request: &PointerMapRequest, info: PointerMapInfo) -> Result<Self> {
        let stage = stage(&request.output)?;
        Ok(Self {
            addresses: BufWriter::new(File::create(stage.path().join("addresses.bin"))?),
            values: BufWriter::new(File::create(stage.path().join("values.unsorted"))?),
            stage,
            output: request.output.clone(),
            suffix: AddressSuffix::parse(request.options.address_suffix.as_deref())?,
            info,
            tail: Vec::new(),
            flags: Vec::new(),
            tail_base: 0,
            end: None,
        })
    }
    fn feed(&mut self, base: u64, data: &[u8], valid: &[u8], cancel: &Cancellation) -> Result<()> {
        if self.end.is_some_and(|end| base < end) {
            return Err(invalid("overlapping pointer map input"));
        }
        if self.end != Some(base) {
            self.tail.clear();
            self.flags.clear();
            self.tail_base = base;
        }
        self.tail.extend_from_slice(data);
        self.flags.extend_from_slice(valid);
        let width = self.info.identity.pointer_width;
        let length = self.tail.len();
        let mut raw = [0; 8];
        if length >= width {
            let alignment = self.info.alignment as u64;
            let first = ((alignment - self.tail_base % alignment) % alignment) as usize;
            for i in (first..=length - width).step_by(self.info.alignment) {
                if i % 8192 == 0 {
                    cancel.check()?;
                }
                let slot = self.tail_base + i as u64;
                if self.flags[i..i + width].contains(&0)
                    || self.suffix.is_some_and(|s| !s.matches(slot))
                {
                    continue;
                }
                raw[..width].copy_from_slice(&self.tail[i..i + width]);
                let value = u64::from_le_bytes(raw);
                write_pair(&mut self.addresses, (slot, value))?;
                write_pair(&mut self.values, (value, slot))?;
                self.info.pointers += 1;
            }
        }
        let keep = length.min(width - 1);
        let remove = length - keep;
        self.tail.copy_within(remove.., 0);
        self.tail.truncate(keep);
        self.flags.copy_within(remove.., 0);
        self.flags.truncate(keep);
        self.tail_base += remove as u64;
        self.end = base.checked_add(data.len() as u64);
        if self.end.is_none() {
            return Err(invalid("pointer map address overflow"));
        }
        Ok(())
    }
    fn finish(mut self, cancel: &Cancellation) -> Result<PointerMap> {
        self.addresses.flush()?;
        self.values.flush()?;
        drop(self.addresses);
        drop(self.values);
        let sort_peak = sort_pairs(
            &self.stage.path().join("values.unsorted"),
            &self.stage.path().join("values.bin"),
            self.info.options.memory_budget / 2,
            cancel,
        )?;
        std::fs::remove_file(self.stage.path().join("values.unsorted"))?;
        self.info.complete &= self.info.readable_bytes == self.info.requested_bytes;
        if self.info.finished_us == 0 {
            self.info.finished_us = unix_micros();
        }
        self.info.files = ["addresses.bin", "values.bin"]
            .into_iter()
            .map(|name| digest(self.stage.path(), name, cancel))
            .collect::<Result<_>>()?;
        self.info.file_bytes = self.info.files.iter().map(|f| f.bytes).sum();
        self.info.peak_file_bytes = self.info.file_bytes + sort_peak;
        write_json(&self.stage.path().join("map.json"), &self.info)?;
        publish(self.stage, &self.output, cancel)?;
        PointerMap::open(self.output)
    }
}
