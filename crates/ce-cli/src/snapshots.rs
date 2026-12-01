use ce_core::*;
use clap::{Args, Subcommand};
use serde_json::{Value, json};
use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering},
};

#[derive(Subcommand)]
pub enum Action {
    Capture(Box<CaptureArgs>),
    Info {
        directory: PathBuf,
        #[arg(long)]
        frame: Option<u64>,
    },
    Verify {
        directory: PathBuf,
    },
    Export {
        directory: PathBuf,
        #[arg(long, default_value_t = 0)]
        frame: u64,
        #[arg(long, default_value = "jsonl")]
        format: String,
        #[arg(long)]
        output: PathBuf,
    },
    Diff {
        left: PathBuf,
        right: PathBuf,
        #[arg(long, default_value_t = 0)]
        left_frame: u64,
        #[arg(long, default_value_t = 0)]
        right_frame: u64,
        #[arg(long)]
        output: PathBuf,
    },
}
#[derive(Args)]
pub struct CaptureArgs {
    output: Option<PathBuf>,
    #[arg(long)]
    config: Option<PathBuf>,
    #[arg(long)]
    save_config: Option<PathBuf>,
    #[arg(long)]
    mode: Option<SnapshotMode>,
    #[arg(long)]
    sampling: Option<SamplingMode>,
    #[arg(long)]
    source: Option<String>,
    #[arg(long = "type")]
    value_type: Option<ValueType>,
    #[arg(long)]
    value: Option<String>,
    #[arg(long)]
    scan_mode: Option<ScanMode>,
    #[arg(long)]
    upper: Option<String>,
    #[arg(long)]
    epsilon: Option<f64>,
    #[arg(long)]
    rounding: Option<FloatMatchMode>,
    #[arg(long)]
    copy_on_write: Option<bool>,
    #[arg(long)]
    address_suffix: Option<String>,
    #[arg(long)]
    start: Option<String>,
    #[arg(long)]
    end: Option<String>,
    #[arg(long)]
    module: Option<String>,
    #[arg(long)]
    alignment: Option<usize>,
    #[arg(long)]
    writable: Option<bool>,
    #[arg(long)]
    executable: Option<bool>,
    #[arg(long)]
    kind: Option<String>,
    #[arg(long)]
    addresses: Option<PathBuf>,
    #[arg(long)]
    ids: Option<String>,
    #[arg(long)]
    before: Option<u64>,
    #[arg(long)]
    after: Option<u64>,
    #[arg(long)]
    frames: Option<u64>,
    #[arg(long)]
    interval_ms: Option<u64>,
    #[arg(long, num_args=0..=1, default_missing_value="true")]
    append: Option<bool>,
    #[arg(long)]
    background: bool,
    #[arg(long)]
    workers: Option<usize>,
    #[arg(long)]
    memory_mib: Option<usize>,
    #[arg(long)]
    chunk_size: Option<usize>,
}
fn json_error(e: serde_json::Error) -> Error {
    invalid(e.to_string())
}
impl CaptureArgs {
    fn request(&self, ctx: &ScriptContext) -> Result<SnapshotRequest> {
        let mut request = if let Some(config) = &self.config {
            serde_json::from_reader(File::open(config)?.take(16 * 1024 * 1024))
                .map_err(json_error)?
        } else {
            let mode = self
                .mode
                .ok_or_else(|| invalid("capture requires --mode or --config"))?;
            let source = if mode == SnapshotMode::MemoryRegions {
                SnapshotSource::Regions {
                    options: ScanOptions::default(),
                }
            } else {
                SnapshotSource::CurrentScan
            };
            SnapshotRequest::new(
                self.output
                    .clone()
                    .ok_or_else(|| invalid("capture output is required"))?,
                mode,
                source,
            )
        };
        if let Some(output) = &self.output {
            request.output = output.clone();
        }
        if let Some(mode) = self.mode {
            request.mode = mode;
        }
        if let Some(sampling) = self.sampling {
            request.sampling = sampling;
        }
        if let Some(source) = &self.source {
            let same = matches!(
                (source.as_str(), &request.source),
                ("scan", SnapshotSource::Scan { .. })
                    | ("current-scan", SnapshotSource::CurrentScan)
                    | ("table", SnapshotSource::Table { .. })
                    | ("addresses", SnapshotSource::Addresses { .. })
                    | ("regions", SnapshotSource::Regions { .. })
            );
            if !same {
                request.source = match source.as_str() {
                    "scan" => SnapshotSource::Scan {
                        value_type: self
                            .value_type
                            .ok_or_else(|| invalid("--source scan requires --type"))?,
                        query: ScanQuery {
                            rounding: self.rounding.unwrap_or_default(),
                            mode: self.scan_mode.unwrap_or(ScanMode::Exact),
                            value: self.value.clone().unwrap_or_default(),
                            upper: self.upper.clone(),
                            epsilon: self.epsilon.unwrap_or(0.0),
                        },
                        options: ScanOptions::default(),
                    },
                    "current-scan" => SnapshotSource::CurrentScan,
                    "table" => SnapshotSource::Table { ids: Vec::new() },
                    "addresses" => SnapshotSource::Addresses {
                        path: self
                            .addresses
                            .clone()
                            .ok_or_else(|| invalid("--source addresses requires --addresses"))?,
                    },
                    "regions" => SnapshotSource::Regions {
                        options: ScanOptions::default(),
                    },
                    _ => {
                        return Err(invalid(
                            "source must be scan, current-scan, table, addresses or regions",
                        ));
                    }
                };
            }
        }
        if let SnapshotSource::Scan {
            value_type, query, ..
        } = &mut request.source
        {
            if let Some(ty) = self.value_type {
                *value_type = ty;
            }
            if let Some(value) = &self.value {
                query.value = value.clone();
            }
            if let Some(mode) = self.scan_mode {
                query.mode = mode;
            }
            if let Some(upper) = &self.upper {
                query.upper = Some(upper.clone());
            }
            if let Some(epsilon) = self.epsilon {
                query.epsilon = epsilon;
            }
            if let Some(rounding) = self.rounding {
                query.rounding = rounding;
            }
        } else if self.value_type.is_some()
            || self.value.is_some()
            || self.scan_mode.is_some()
            || self.upper.is_some()
            || self.epsilon.is_some()
            || self.rounding.is_some()
        {
            return Err(invalid("scan predicate options require --source scan"));
        }
        if let SnapshotSource::Scan { options, .. } | SnapshotSource::Regions { options } =
            &mut request.source
        {
            if let Some(start) = &self.start {
                options.start = ctx.resolve(start)?;
            }
            if let Some(end) = &self.end {
                options.end = ctx.resolve(end)?;
            }
            if let Some(module) = &self.module {
                options.module = Some(module.clone());
            }
            if let Some(alignment) = self.alignment {
                options.alignment = Some(alignment);
            }
            if let Some(cow) = self.copy_on_write {
                options.copy_on_write = Some(cow);
            }
            if let Some(suffix) = &self.address_suffix {
                options.address_suffix = Some(suffix.clone());
            }
            if let Some(writable) = self.writable {
                options.writable = Some(writable);
            }
            if let Some(executable) = self.executable {
                options.executable = Some(executable);
            }
            if let Some(kind) = &self.kind {
                options.kind = Some(match kind.as_str() {
                    "private" => RegionKind::Private,
                    "mapped" => RegionKind::Mapped,
                    "image" => RegionKind::Image,
                    _ => return Err(invalid("kind must be private, mapped or image")),
                });
            }
        } else if self.start.is_some()
            || self.end.is_some()
            || self.module.is_some()
            || self.alignment.is_some()
            || self.copy_on_write.is_some()
            || self.address_suffix.is_some()
            || self.writable.is_some()
            || self.executable.is_some()
            || self.kind.is_some()
        {
            return Err(invalid("region filters require scan or regions source"));
        }
        if let Some(ids) = &self.ids {
            let SnapshotSource::Table { ids: target } = &mut request.source else {
                return Err(invalid("--ids requires table source"));
            };
            *target = ids
                .split(',')
                .map(|s| s.parse().map_err(|_| invalid("invalid CT ID")))
                .collect::<Result<_>>()?;
        }
        if let Some(path) = &self.addresses {
            let SnapshotSource::Addresses { path: target } = &mut request.source else {
                return Err(invalid("--addresses requires addresses source"));
            };
            *target = path.clone();
        }
        if let Some(before) = self.before {
            request.before = Some(before);
        }
        if let Some(after) = self.after {
            request.after = Some(after);
        }
        if let Some(frames) = self.frames {
            request.frames = frames;
        }
        if let Some(interval) = self.interval_ms {
            request.interval_ms = interval;
        }
        if let Some(append) = self.append {
            request.append = append;
        }
        if let Some(workers) = self.workers {
            request.workers = workers;
        }
        if let Some(mib) = self.memory_mib {
            request.memory_budget = mib
                .checked_mul(1024 * 1024)
                .ok_or_else(|| invalid("memory budget overflow"))?;
        }
        if let Some(chunk) = self.chunk_size {
            request.chunk_size = chunk;
        }
        request.validate()?;
        Ok(request)
    }
}
fn output_file(path: &Path, protected: &[&Path]) -> Result<tempfile::NamedTempFile> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent)?;
    let parent = parent.canonicalize()?;
    if protected.iter().any(|root| parent.starts_with(root)) {
        return Err(invalid("export output must be outside the source dataset"));
    }
    Ok(tempfile::NamedTempFile::new_in(parent)?)
}
pub fn execute(session: &mut super::Session, action: Action) -> Result<Value> {
    if let Action::Capture(args) = action {
        let request = args.request(&session.context()?)?;
        let seed = if matches!(request.source, SnapshotSource::CurrentScan) && !request.append {
            Some(
                session
                    .scan
                    .as_ref()
                    .ok_or_else(|| invalid("run scan first"))?
                    .view()?,
            )
        } else {
            None
        };
        if let Some(path) = &args.save_config {
            let mut f = output_file(path, &[])?;
            serde_json::to_writer_pretty(&mut f, &request).map_err(json_error)?;
            f.as_file().sync_all()?;
            f.persist(path).map_err(|e| e.error)?;
        }
        let progress = Arc::new(SnapshotProgress::default());
        let worker_progress = progress.clone();
        let result = session.start_job(args.background, move |ctx| {
            serde_json::to_value(capture_snapshot(&ctx, &request, seed, &worker_progress)?)
                .map_err(json_error)
        })?;
        if let Some(job) = &mut session.job {
            job.snapshot_progress = Some(progress);
        }
        return Ok(result);
    }
    let cancel = Cancellation::default();
    let previous = session
        .interrupt
        .lock()
        .map_err(|_| invalid("interrupt lock"))?
        .replace(cancel.clone());
    let result = (|| match action {
        Action::Info { directory, frame } => {
            let reader = SnapshotReader::open(directory)?;
            if let Some(index) = frame {
                serde_json::to_value(reader.frame(index)?).map_err(json_error)
            } else {
                serde_json::to_value(reader.manifest).map_err(json_error)
            }
        }
        Action::Verify { directory } => {
            let reader = SnapshotReader::open(directory)?;
            reader.verify_with_cancel(&cancel)?;
            Ok(json!({"verified":true,"frames":reader.manifest.frames.len()}))
        }
        Action::Export {
            directory,
            frame,
            format,
            output,
        } => {
            let reader = SnapshotReader::open(directory)?;
            reader.verify_with_cancel(&cancel)?;
            let mut file = output_file(&output, &[&reader.root])?;
            let count = reader.export(frame, &format, &mut file, &cancel)?;
            file.as_file().sync_all()?;
            file.persist(&output).map_err(|e| e.error)?;
            Ok(json!({"output":output,"rows":count}))
        }
        Action::Diff {
            left,
            right,
            left_frame,
            right_frame,
            output,
        } => {
            let left = SnapshotReader::open(left)?;
            let right = SnapshotReader::open(right)?;
            let mut file = output_file(&output, &[&left.root, &right.root])?;
            let stats = diff_snapshots(&left, left_frame, &right, right_frame, &mut file, &cancel)?;
            file.as_file().sync_all()?;
            file.persist(&output).map_err(|e| e.error)?;
            Ok(json!({"output":output,"stats":stats}))
        }
        Action::Capture(_) => unreachable!(),
    })();
    *session
        .interrupt
        .lock()
        .map_err(|_| invalid("interrupt lock"))? = previous;
    result
}
pub fn progress(job: Option<&super::Job>) -> Value {
    job.and_then(|j|j.snapshot_progress.as_ref()).map_or(Value::Null,|p|json!({"frames":p.frames.load(Ordering::Relaxed),"records":p.records.load(Ordering::Relaxed),"bytes":p.bytes.load(Ordering::Relaxed)}))
}
