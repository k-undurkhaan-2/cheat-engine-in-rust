use super::*;
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::PathBuf;

#[repr(C)]
pub struct CeControlSpec {
    pub struct_size: u32,
    pub request_version: u32,
    pub request_json: *const u8,
    pub request_length: u64,
}
#[repr(C)]
#[derive(Default)]
pub struct CeControlResult {
    pub struct_size: u32,
    pub reserved: u32,
    pub handle: u64,
    pub length: u64,
}
#[repr(C)]
pub struct CeRawPageSpec {
    pub struct_size: u32,
    pub reserved: u32,
    pub handle: u64,
    pub offset: u64,
    pub capacity: u64,
    pub addresses: *mut u64,
    pub values: *mut u8,
    pub value_capacity: u64,
}
#[repr(C)]
#[derive(Default)]
pub struct CeRawPageResult {
    pub struct_size: u32,
    pub width: u32,
    pub count: u64,
    pub value_type: u32,
    pub reserved: u32,
}
#[repr(C)]
pub struct CeApiV3 {
    pub base: CeApiV2,
    pub control:
        unsafe extern "C" fn(*mut c_void, *const CeControlSpec, *mut CeControlResult) -> CeStatus,
    pub response_read: unsafe extern "C" fn(*mut c_void, u64, u64, *mut u8, u64) -> CeStatus,
    pub response_close: unsafe extern "C" fn(*mut c_void, u64) -> CeStatus,
    pub scan_raw_page:
        unsafe extern "C" fn(*mut c_void, *const CeRawPageSpec, *mut CeRawPageResult) -> CeStatus,
}
#[derive(Deserialize)]
#[serde(tag = "operation", rename_all = "kebab-case", deny_unknown_fields)]
enum Control {
    ScanBegin {
        value_type: ValueType,
        query: ScanQuery,
        #[serde(default)]
        options: ScanOptions,
    },
    ScanNext {
        handle: u64,
        query: ScanQuery,
    },
    ScanStats {
        handle: u64,
    },
    Pointer {
        command: PointerCommand,
    },
    TableExport {
        output: PathBuf,
    },
}
fn execute(s: &State, request: Control) -> Result<Value> {
    match request {
        Control::ScanBegin {
            value_type,
            query,
            options,
        } => {
            let mut scan = ScanSession::new(s.context.memory.clone(), value_type, options);
            let stats = scan.first(query, &s.context.cancel)?;
            let metadata = scan.view()?.metadata().clone();
            let handle = s.next.fetch_add(1, Ordering::Relaxed);
            s.scans
                .lock()
                .map_err(|_| invalid("scan lock"))?
                .insert(handle, scan);
            Ok(json!({"handle":handle,"stats":stats,"metadata":metadata}))
        }
        Control::ScanNext { handle, query } => {
            let mut scans = s.scans.lock().map_err(|_| invalid("scan lock"))?;
            let scan = scans
                .get_mut(&handle)
                .ok_or_else(|| invalid("unknown scan handle"))?;
            let stats = scan.next(query, &s.context.cancel)?;
            Ok(json!({"handle":handle,"stats":stats,"metadata":scan.view()?.metadata()}))
        }
        Control::ScanStats { handle } => {
            let scans = s.scans.lock().map_err(|_| invalid("scan lock"))?;
            let scan = scans
                .get(&handle)
                .ok_or_else(|| invalid("unknown scan handle"))?;
            Ok(json!({"handle":handle,"stats":scan.stats(),"metadata":scan.view()?.metadata()}))
        }
        Control::Pointer { command } => {
            if matches!(command, PointerCommand::AddToTable { .. }) {
                return Err(invalid(
                    "C++ pointer operations export CT files; table editing is available through CLI/Lua",
                ));
            }
            execute_pointer_command(
                Some(&s.context),
                command,
                &s.context.cancel,
                &PointerProgress::default(),
            )
        }
        Control::TableExport { output } => {
            s.context
                .table
                .lock()
                .map_err(|_| invalid("table lock"))?
                .save(&output)?;
            Ok(json!({"output":output}))
        }
    }
}
pub(super) unsafe extern "C" fn control(
    ctx: *mut c_void,
    spec: *const CeControlSpec,
    out: *mut CeControlResult,
) -> CeStatus {
    unsafe {
        invoke(ctx, |s| {
            if spec.is_null() || out.is_null() {
                return Err(invalid("null control specification/result"));
            }
            let spec = &*spec;
            if spec.struct_size < std::mem::size_of::<CeControlSpec>() as u32
                || spec.request_version != 1
                || (*out).struct_size < std::mem::size_of::<CeControlResult>() as u32
            {
                return Err(invalid("unsupported control ABI size or request version"));
            }
            let request = serde_json::from_str(&string(spec.request_json, spec.request_length)?)
                .map_err(|e| invalid(e.to_string()))?;
            let value = execute(s, request)?;
            let bytes = serde_json::to_vec(&value).map_err(|e| invalid(e.to_string()))?;
            let mut responses = s.responses.lock().map_err(|_| invalid("response lock"))?;
            if bytes.len() > 64 * 1024 * 1024
                || responses.values().map(Vec::len).sum::<usize>() + bytes.len() > 128 * 1024 * 1024
            {
                return Err(invalid(
                    "close outstanding control responses before requesting more data",
                ));
            }
            let handle = s.next.fetch_add(1, Ordering::Relaxed);
            let length = bytes.len() as u64;
            responses.insert(handle, bytes);
            *out = CeControlResult {
                struct_size: std::mem::size_of::<CeControlResult>() as u32,
                reserved: 0,
                handle,
                length,
            };
            Ok(length)
        })
    }
}
pub(super) unsafe extern "C" fn response_read(
    ctx: *mut c_void,
    handle: u64,
    offset: u64,
    output: *mut u8,
    capacity: u64,
) -> CeStatus {
    unsafe {
        invoke(ctx, |s| {
            if capacity > 64 * 1024 * 1024 {
                return Err(invalid("response buffer exceeds 64 MiB"));
            }
            let responses = s.responses.lock().map_err(|_| invalid("response lock"))?;
            let bytes = responses
                .get(&handle)
                .ok_or_else(|| invalid("unknown response handle"))?;
            let offset =
                usize::try_from(offset).map_err(|_| invalid("response offset overflow"))?;
            if offset > bytes.len() {
                return Err(invalid("response offset out of range"));
            }
            let n = (bytes.len() - offset).min(capacity as usize);
            bytes_mut(output, n as u64)?.copy_from_slice(&bytes[offset..offset + n]);
            Ok(n as u64)
        })
    }
}
pub(super) unsafe extern "C" fn response_close(ctx: *mut c_void, handle: u64) -> CeStatus {
    unsafe {
        invoke(ctx, |s| {
            s.responses
                .lock()
                .map_err(|_| invalid("response lock"))?
                .remove(&handle)
                .ok_or_else(|| invalid("unknown response handle"))?;
            Ok(0)
        })
    }
}
pub(super) unsafe extern "C" fn scan_raw_page(
    ctx: *mut c_void,
    spec: *const CeRawPageSpec,
    out: *mut CeRawPageResult,
) -> CeStatus {
    unsafe {
        invoke(ctx, |s| {
            if spec.is_null() || out.is_null() {
                return Err(invalid("null raw page specification/result"));
            }
            let spec = &*spec;
            if spec.struct_size < std::mem::size_of::<CeRawPageSpec>() as u32
                || spec.reserved != 0
                || (*out).struct_size < std::mem::size_of::<CeRawPageResult>() as u32
                || spec.capacity > 100_000
                || spec.value_capacity > 64 * 1024 * 1024
            {
                return Err(invalid("invalid raw page specification"));
            }
            let view = s
                .scans
                .lock()
                .map_err(|_| invalid("scan lock"))?
                .get(&spec.handle)
                .ok_or_else(|| invalid("unknown scan handle"))?
                .view()?;
            let count = spec
                .capacity
                .min(view.stats().matches.saturating_sub(spec.offset));
            let width = view.metadata().width;
            let needed = count
                .checked_mul(width as u64)
                .ok_or_else(|| invalid("page buffer size overflow"))?;
            if needed > spec.value_capacity
                || count != 0 && (spec.addresses.is_null() || spec.values.is_null())
            {
                return Err(invalid("raw page buffers are too small"));
            }
            let rows = view.raw_page(spec.offset, count as usize)?;
            let values = bytes_mut(spec.values, needed)?;
            for (i, row) in rows.iter().enumerate() {
                *spec.addresses.add(i) = row.address;
                values[i * width..(i + 1) * width].copy_from_slice(&row.bytes);
            }
            *out = CeRawPageResult {
                struct_size: std::mem::size_of::<CeRawPageResult>() as u32,
                width: width as u32,
                count: rows.len() as u64,
                value_type: view.metadata().value_type as u32,
                reserved: 0,
            };
            Ok(rows.len() as u64)
        })
    }
}
