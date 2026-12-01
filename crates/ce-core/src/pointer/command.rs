use super::*;
use serde_json::{Value, json};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PointerInput {
    pub map: Option<PathBuf>,
    pub snapshot: Option<PathBuf>,
    pub frame: u64,
    pub options: ScanOptions,
}
impl PointerInput {
    fn prepare(
        &self,
        context: Option<&ScriptContext>,
        output: PathBuf,
        cancel: &Cancellation,
        progress: &PointerProgress,
    ) -> Result<PointerMap> {
        if self.map.is_some() && self.snapshot.is_some() {
            return Err(invalid("choose a map or snapshot source"));
        }
        if let Some(path) = &self.map {
            let o = &self.options;
            if self.frame != 0
                || o.start != 0
                || o.end != u64::MAX
                || o.module.is_some()
                || o.address_suffix.is_some()
                || o.writable.is_some()
                || o.executable.is_some()
                || o.copy_on_write.is_some()
                || o.kind.is_some()
            {
                return Err(invalid(
                    "capture filters cannot be applied to an existing pointer map; create a filtered map first",
                ));
            }
            return PointerMap::open(path);
        }
        let request = PointerMapRequest {
            output,
            options: self.options.clone(),
        };
        if let Some(path) = &self.snapshot {
            PointerMap::from_snapshot(
                &SnapshotReader::open(path)?,
                self.frame,
                &request,
                cancel,
                progress,
            )
        } else {
            PointerMap::capture(
                &*context
                    .ok_or_else(|| invalid("live pointer capture requires an attached process"))?
                    .memory,
                &request,
                cancel,
                progress,
            )
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "kebab-case", deny_unknown_fields)]
pub enum PointerCommand {
    Map {
        #[serde(default)]
        input: PointerInput,
        output: PathBuf,
    },
    Scan {
        #[serde(default)]
        input: PointerInput,
        request: PointerScanRequest,
    },
    Rescan {
        #[serde(default)]
        input: PointerInput,
        previous: PathBuf,
        request: PointerScanRequest,
    },
    Info {
        directory: PathBuf,
    },
    Verify {
        directory: PathBuf,
    },
    Results {
        directory: PathBuf,
        #[serde(default)]
        offset: u64,
        #[serde(default = "page_limit")]
        limit: usize,
    },
    Export {
        directory: PathBuf,
        output: PathBuf,
        format: String,
        #[serde(default)]
        offset: u64,
        limit: Option<u64>,
        value_type: Option<ValueType>,
    },
    AddToTable {
        directory: PathBuf,
        #[serde(default)]
        offset: u64,
        #[serde(default = "page_limit")]
        limit: usize,
        value_type: ValueType,
        parent: Option<u32>,
    },
}
fn page_limit() -> usize {
    100
}
pub fn execute_pointer_command(
    context: Option<&ScriptContext>,
    command: PointerCommand,
    cancel: &Cancellation,
    progress: &PointerProgress,
) -> Result<Value> {
    fn encode(value: impl Serialize) -> Result<Value> {
        serde_json::to_value(value).map_err(|e| invalid(e.to_string()))
    }
    let search = match &command {
        PointerCommand::Scan { input, request } => Some((input, request, None)),
        PointerCommand::Rescan {
            input,
            request,
            previous,
        } => Some((input, request, Some(previous))),
        _ => None,
    };
    if let Some((input, request, previous)) = search {
        let temporary = tempfile::tempdir()?;
        let map = input.prepare(
            context,
            temporary.path().join("source.cerptrmap"),
            cancel,
            progress,
        )?;
        let results = if let Some(previous) = previous {
            rescan_pointers(
                &PointerResults::open(previous)?,
                &map,
                request,
                cancel,
                progress,
            )?
        } else {
            scan_pointers(&map, request, cancel, progress)?
        };
        return encode(results.info);
    }
    match command {
        PointerCommand::Map { input, output } => {
            if input.map.is_some() {
                return Err(invalid("map creation requires live memory or a snapshot"));
            }
            encode(input.prepare(context, output, cancel, progress)?.info)
        }
        PointerCommand::Scan { input, request }
        | PointerCommand::Rescan {
            input,
            request,
            previous: _,
        } => {
            let _ = (input, request);
            unreachable!()
        }
        PointerCommand::Info { directory } => {
            if directory.join("map.json").is_file() {
                encode(PointerMap::open(directory)?.info)
            } else {
                serde_json::to_value(PointerResults::open(directory)?.info)
                    .map_err(|e| invalid(e.to_string()))
            }
        }
        PointerCommand::Verify { directory } => {
            if directory.join("map.json").is_file() {
                PointerMap::open(directory)?.verify(cancel)?;
            } else {
                PointerResults::open(directory)?.verify(cancel)?;
            }
            Ok(json!({"verified":true}))
        }
        PointerCommand::Results {
            directory,
            offset,
            limit,
        } => {
            let results = PointerResults::open(directory)?;
            Ok(json!({"report":results.info.report,"results":results.page(offset, limit)?}))
        }
        PointerCommand::Export {
            directory,
            output,
            format,
            offset,
            limit,
            value_type,
        } => {
            let results = PointerResults::open(directory)?;
            results.verify(cancel)?;
            let count = results.export(&output, &format, offset, limit, value_type, cancel)?;
            Ok(json!({"output":output,"records":count}))
        }
        PointerCommand::AddToTable {
            directory,
            offset,
            limit,
            value_type,
            parent,
        } => {
            let results = PointerResults::open(directory)?;
            results.verify(cancel)?;
            let rows = results.page(offset, limit)?;
            let ctx =
                context.ok_or_else(|| invalid("adding records requires an attached session"))?;
            let mut table = ctx.table.lock().map_err(|_| invalid("table lock"))?;
            let mut updated = table.clone();
            let mut ids = Vec::new();
            for (i, row) in rows.into_iter().enumerate() {
                cancel.check()?;
                ids.push(row.path.add_to_table(
                    &mut updated,
                    &format!("Pointer {}", offset + i as u64),
                    value_type,
                    parent,
                )?);
            }
            *table = updated;
            Ok(json!({"ids":ids}))
        }
    }
}
