use crate::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum TableBatchOperation {
    #[default]
    Read,
    Write,
    Activate,
    Deactivate,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TableBatchRequest {
    pub operation: TableBatchOperation,
    #[serde(default)]
    pub ids: Vec<u32>,
    #[serde(default)]
    pub recursive: bool,
    #[serde(default)]
    pub include_scripts: bool,
    #[serde(default)]
    pub stop_on_error: bool,
    #[serde(default)]
    pub values: BTreeMap<u32, String>,
    #[serde(default)]
    pub verify: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TableBatchItem {
    pub id: u32,
    pub status: String,
    pub transferred: usize,
    pub value: Option<String>,
    pub error: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TableBatchReport {
    pub items: Vec<TableBatchItem>,
    pub completed: bool,
}
impl ScriptContext {
    pub fn set_record_field(&self, id: u32, field: &str, value: &str) -> Result<()> {
        let mut table = self.table.lock().map_err(|_| invalid("table lock"))?;
        // Validate on a clone before changing the freeze state or live table.
        let mut updated = table.clone();
        updated.set(id, field, value)?;
        if self
            .active_scripts
            .lock()
            .map_err(|_| invalid("script state lock"))?
            .contains(&id)
        {
            return Err(invalid(
                "disable the active script through the session coordinator before editing it",
            ));
        }
        if matches!(
            field,
            "address" | "type" | "length" | "offsets" | "group" | "script"
        ) {
            self.freezes.remove(id);
        }
        *table = updated;
        Ok(())
    }
    pub fn read_record(&self, id: u32) -> Result<String> {
        let record = self
            .table
            .lock()
            .map_err(|_| invalid("table lock"))?
            .record(id)?;
        record.ensure_supported()?;
        let ty = record
            .value_type
            .ok_or_else(|| invalid("entry is not a supported value"))?;
        let width = ty.width().unwrap_or(record.length);
        if width == 0 || width > 16 * 1024 * 1024 {
            return Err(invalid("invalid record value length"));
        }
        let mut data = vec![0; width];
        read_exact(
            &*self.memory,
            record.address.resolve(&*self.memory, &self.symbols)?,
            &mut data,
        )?;
        Ok(ty.format(&data))
    }
}
pub fn execute_table_batch(
    context: &ScriptContext,
    request: &TableBatchRequest,
    mut script: impl FnMut(u32, bool) -> Result<()>,
) -> Result<TableBatchReport> {
    let mut ids = context
        .table
        .lock()
        .map_err(|_| invalid("table lock"))?
        .selected_ids(&request.ids, request.recursive)?;
    if request.operation == TableBatchOperation::Deactivate {
        ids.reverse();
    }
    let mut report = TableBatchReport {
        items: Vec::new(),
        completed: true,
    };
    let mut stopped = false;
    for id in ids {
        if context.cancel.is_cancelled() {
            stopped = true;
            report.completed = false;
        }
        let mut item = TableBatchItem {
            id,
            status: "success".into(),
            transferred: 0,
            value: None,
            error: None,
        };
        if stopped {
            item.status = "skipped".into();
            item.error = Some("batch stopped".into());
            report.items.push(item);
            continue;
        }
        let result = (|| {
            context.check()?;
            let record = context
                .table
                .lock()
                .map_err(|_| invalid("table lock"))?
                .record(id)?;
            if record.script.is_some() {
                if !request.include_scripts
                    || matches!(
                        request.operation,
                        TableBatchOperation::Read | TableBatchOperation::Write
                    )
                {
                    item.status = "skipped".into();
                    item.error = Some("script entry excluded".into());
                    return Ok(());
                }
                record.ensure_supported()?;
                return script(id, request.operation == TableBatchOperation::Activate);
            }
            if record.group {
                item.status = "skipped".into();
                item.error = Some("group container".into());
                return Ok(());
            }
            record.ensure_supported()?;
            match request.operation {
                TableBatchOperation::Read => {
                    item.value = Some(context.read_record(id)?);
                    item.transferred = record
                        .value_type
                        .and_then(ValueType::width)
                        .unwrap_or(record.length);
                }
                TableBatchOperation::Write => {
                    item.transferred = context.write_record(
                        id,
                        request
                            .values
                            .get(&id)
                            .ok_or_else(|| invalid("missing value for record"))?,
                        request.verify,
                    )?;
                }
                TableBatchOperation::Activate => context.set_active(id, true)?,
                TableBatchOperation::Deactivate => context.set_active(id, false)?,
            }
            Ok(())
        })();
        if let Err(error) = result {
            if let Error::Memory { transferred, .. } = &error {
                item.transferred = *transferred;
            }
            item.status = "failed".into();
            item.error = Some(error.to_string());
            if request.stop_on_error {
                stopped = true;
                report.completed = false;
            }
        }
        report.items.push(item);
    }
    Ok(report)
}
