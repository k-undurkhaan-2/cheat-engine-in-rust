use ce_core::*;
#[path = "abi_v3.rs"]
mod v3;
use std::{
    collections::BTreeMap,
    ffi::c_void,
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
};
pub use v3::*;

pub const ABI_VERSION: u32 = 1;
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct CeStatus {
    pub code: i32,
    pub win32: u32,
    pub transferred: u64,
}
#[repr(C)]
pub struct CeRequest {
    pub address: u64,
    pub buffer: *mut u8,
    pub length: u64,
    pub status: CeStatus,
}
#[repr(C)]
pub struct CeScanSpec {
    pub value_type: u32,
    pub mode: u32,
    pub start: u64,
    pub end: u64,
    pub alignment: u32,
    pub workers: u32,
    pub epsilon: f64,
    pub value: *const u8,
    pub value_length: u64,
    pub upper: *const u8,
    pub upper_length: u64,
}
#[repr(C)]
pub struct CeApiV1 {
    pub abi_version: u32,
    pub struct_size: u32,
    pub context: *mut c_void,
    pub pointer_width: u32,
    pub reserved: u32,
    pub read: unsafe extern "C" fn(*mut c_void, u64, *mut u8, u64) -> CeStatus,
    pub write: unsafe extern "C" fn(*mut c_void, u64, *const u8, u64) -> CeStatus,
    pub read_many: unsafe extern "C" fn(*mut c_void, *mut CeRequest, u64) -> CeStatus,
    pub write_many: unsafe extern "C" fn(*mut c_void, *mut CeRequest, u64) -> CeStatus,
    pub resolve: unsafe extern "C" fn(*mut c_void, *const u8, u64, *mut u64) -> CeStatus,
    pub scan_begin: unsafe extern "C" fn(*mut c_void, *const CeScanSpec, *mut u64) -> CeStatus,
    pub scan_next: unsafe extern "C" fn(*mut c_void, u64, *const CeScanSpec, *mut u64) -> CeStatus,
    pub scan_page: unsafe extern "C" fn(*mut c_void, u64, u64, *mut u64, u64) -> CeStatus,
    pub scan_close: unsafe extern "C" fn(*mut c_void, u64) -> CeStatus,
    pub should_stop: unsafe extern "C" fn(*mut c_void) -> u32,
    pub log: unsafe extern "C" fn(*mut c_void, *const u8, u64) -> CeStatus,
}
#[repr(C)]
pub struct CeSnapshotSpec {
    pub struct_size: u32,
    pub reserved: u32,
    pub request_json: *const u8,
    pub request_length: u64,
    pub scan_handle: u64,
}
#[repr(C)]
#[derive(Default)]
pub struct CeSnapshotResult {
    pub struct_size: u32,
    pub complete: u32,
    pub frames_written: u64,
    pub total_frames: u64,
    pub records: u64,
    pub valid_records: u64,
    pub matching_records: u64,
}
#[repr(C)]
pub struct CeApiV2 {
    pub base: CeApiV1,
    pub snapshot_capture:
        unsafe extern "C" fn(*mut c_void, *const CeSnapshotSpec, *mut CeSnapshotResult) -> CeStatus,
}
struct State {
    responses: Mutex<BTreeMap<u64, Vec<u8>>>,
    context: ScriptContext,
    scans: Mutex<BTreeMap<u64, ScanSession>>,
    next: AtomicU64,
}
fn status(result: Result<u64>) -> CeStatus {
    match result {
        Ok(n) => CeStatus {
            transferred: n,
            ..CeStatus::default()
        },
        Err(Error::Memory {
            code, transferred, ..
        }) => CeStatus {
            code: 1,
            win32: code,
            transferred: transferred as u64,
        },
        Err(Error::Cancelled) => CeStatus {
            code: 2,
            ..CeStatus::default()
        },
        Err(Error::ProcessExited) => CeStatus {
            code: 3,
            ..CeStatus::default()
        },
        Err(Error::IncompleteScan { matches }) => CeStatus {
            code: 6,
            transferred: matches,
            ..CeStatus::default()
        },
        Err(_) => CeStatus {
            code: 4,
            ..CeStatus::default()
        },
    }
}
unsafe fn invoke(context: *mut c_void, f: impl FnOnce(&State) -> Result<u64>) -> CeStatus {
    if context.is_null() {
        return status(Err(invalid("null context")));
    }
    match catch_unwind(AssertUnwindSafe(|| {
        // The API and state exist only for the synchronous plugin entry call.
        let state = unsafe { &*(context.cast::<State>()) };
        state.context.cancel.check()?;
        let result = f(state);
        if let Err(e) = &result {
            state.context.log(e.to_string());
        }
        result
    })) {
        Ok(result) => status(result),
        Err(_) => CeStatus {
            code: 5,
            ..CeStatus::default()
        },
    }
}
unsafe fn bytes<'a>(pointer: *const u8, length: u64) -> Result<&'a [u8]> {
    if length == 0 {
        return Ok(&[]);
    }
    if pointer.is_null() || length > isize::MAX as u64 {
        return Err(invalid("invalid buffer"));
    }
    Ok(unsafe { std::slice::from_raw_parts(pointer, length as usize) })
}
unsafe fn bytes_mut<'a>(pointer: *mut u8, length: u64) -> Result<&'a mut [u8]> {
    if length == 0 {
        return Ok(&mut []);
    }
    if pointer.is_null() || length > isize::MAX as u64 {
        return Err(invalid("invalid buffer"));
    }
    Ok(unsafe { std::slice::from_raw_parts_mut(pointer, length as usize) })
}
unsafe fn string(pointer: *const u8, length: u64) -> Result<String> {
    if length > 16 * 1024 * 1024 {
        return Err(invalid("string exceeds 16 MiB"));
    }
    std::str::from_utf8(unsafe { bytes(pointer, length)? })
        .map(str::to_owned)
        .map_err(|e| invalid(e.to_string()))
}
unsafe extern "C" fn read(
    ctx: *mut c_void,
    address: u64,
    buffer: *mut u8,
    length: u64,
) -> CeStatus {
    unsafe {
        invoke(ctx, |s| {
            s.context
                .memory
                .read_into(address, bytes_mut(buffer, length)?)
                .map(|n| n as u64)
        })
    }
}
unsafe extern "C" fn write(
    ctx: *mut c_void,
    address: u64,
    buffer: *const u8,
    length: u64,
) -> CeStatus {
    unsafe {
        invoke(ctx, |s| {
            write_exact(&*s.context.memory, address, bytes(buffer, length)?, false)
                .map(|n| n as u64)
        })
    }
}
unsafe fn batch(ctx: *mut c_void, requests: *mut CeRequest, count: u64, writing: bool) -> CeStatus {
    unsafe {
        invoke(ctx, |s| {
            if count > 100000 || (count != 0 && requests.is_null()) {
                return Err(invalid("invalid batch"));
            }
            if count == 0 {
                return Ok(0);
            }
            for request in std::slice::from_raw_parts_mut(requests, count as usize) {
                s.context.cancel.check()?;
                request.status = if writing {
                    status(
                        write_exact(
                            &*s.context.memory,
                            request.address,
                            bytes(request.buffer, request.length)?,
                            false,
                        )
                        .map(|n| n as u64),
                    )
                } else {
                    status(
                        s.context
                            .memory
                            .read_into(request.address, bytes_mut(request.buffer, request.length)?)
                            .map(|n| n as u64),
                    )
                };
            }
            Ok(count)
        })
    }
}
unsafe extern "C" fn read_many(ctx: *mut c_void, requests: *mut CeRequest, count: u64) -> CeStatus {
    unsafe { batch(ctx, requests, count, false) }
}
unsafe extern "C" fn write_many(
    ctx: *mut c_void,
    requests: *mut CeRequest,
    count: u64,
) -> CeStatus {
    unsafe { batch(ctx, requests, count, true) }
}
unsafe extern "C" fn resolve(
    ctx: *mut c_void,
    text: *const u8,
    length: u64,
    output: *mut u64,
) -> CeStatus {
    unsafe {
        invoke(ctx, |s| {
            if output.is_null() {
                return Err(invalid("null output"));
            }
            *output = s.context.resolve(&string(text, length)?)?;
            Ok(1)
        })
    }
}
fn value_type(code: u32) -> Result<ValueType> {
    match code {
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
        _ => Err(invalid("invalid native value type")),
    }
}
unsafe fn query(spec: &CeScanSpec) -> Result<ScanQuery> {
    let mode = match spec.mode {
        0 => ScanMode::Exact,
        1 => ScanMode::Range,
        2 => ScanMode::Unknown,
        3 => ScanMode::Changed,
        4 => ScanMode::Unchanged,
        5 => ScanMode::Increased,
        6 => ScanMode::Decreased,
        _ => return Err(invalid("invalid native scan mode")),
    };
    Ok(ScanQuery {
        mode,
        value: unsafe { string(spec.value, spec.value_length)? },
        upper: if spec.upper_length == 0 {
            None
        } else {
            Some(unsafe { string(spec.upper, spec.upper_length)? })
        },
        epsilon: spec.epsilon,
        rounding: FloatMatchMode::Native,
    })
}
unsafe extern "C" fn scan_begin(
    ctx: *mut c_void,
    spec: *const CeScanSpec,
    output: *mut u64,
) -> CeStatus {
    unsafe {
        invoke(ctx, |s| {
            if spec.is_null() || output.is_null() {
                return Err(invalid("null scan specification or output"));
            }
            let spec = &*spec;
            let mut options = ScanOptions {
                start: spec.start,
                end: spec.end,
                alignment: if spec.alignment == 0 {
                    None
                } else {
                    Some(spec.alignment as usize)
                },
                ..ScanOptions::default()
            };
            if spec.workers != 0 {
                options.workers = spec.workers as usize;
            }
            let mut scan = ScanSession::new(
                s.context.memory.clone(),
                value_type(spec.value_type)?,
                options,
            );
            let stats = scan.first(query(spec)?, &s.context.cancel)?;
            let id = s.next.fetch_add(1, Ordering::Relaxed);
            s.scans
                .lock()
                .map_err(|_| invalid("scan lock"))?
                .insert(id, scan);
            *output = id;
            if stats.complete {
                Ok(stats.matches)
            } else {
                Err(Error::IncompleteScan {
                    matches: stats.matches,
                })
            }
        })
    }
}
unsafe extern "C" fn scan_next(
    ctx: *mut c_void,
    id: u64,
    spec: *const CeScanSpec,
    matches: *mut u64,
) -> CeStatus {
    unsafe {
        invoke(ctx, |s| {
            if spec.is_null() || matches.is_null() {
                return Err(invalid("null scan specification or output"));
            }
            let mut scans = s.scans.lock().map_err(|_| invalid("scan lock"))?;
            let scan = scans
                .get_mut(&id)
                .ok_or_else(|| invalid("unknown scan handle"))?;
            if value_type((*spec).value_type)? != scan.value_type {
                return Err(invalid("scan type cannot change"));
            }
            let stats = scan.next(query(&*spec)?, &s.context.cancel)?;
            *matches = stats.matches;
            if stats.complete {
                Ok(stats.matches)
            } else {
                Err(Error::IncompleteScan {
                    matches: stats.matches,
                })
            }
        })
    }
}
unsafe extern "C" fn scan_page(
    ctx: *mut c_void,
    id: u64,
    offset: u64,
    output: *mut u64,
    capacity: u64,
) -> CeStatus {
    unsafe {
        invoke(ctx, |s| {
            if capacity > 100000 || (capacity != 0 && output.is_null()) {
                return Err(invalid("invalid scan page buffer"));
            }
            let scans = s.scans.lock().map_err(|_| invalid("scan lock"))?;
            let scan = scans
                .get(&id)
                .ok_or_else(|| invalid("unknown scan handle"))?;
            let page = scan.page(offset, capacity as usize)?;
            for (index, result) in page.iter().enumerate() {
                *output.add(index) = result.address;
            }
            Ok(page.len() as u64)
        })
    }
}
unsafe extern "C" fn scan_close(ctx: *mut c_void, id: u64) -> CeStatus {
    unsafe {
        invoke(ctx, |s| {
            s.scans
                .lock()
                .map_err(|_| invalid("scan lock"))?
                .remove(&id)
                .ok_or_else(|| invalid("unknown scan handle"))?;
            Ok(0)
        })
    }
}
unsafe extern "C" fn should_stop(ctx: *mut c_void) -> u32 {
    if ctx.is_null() {
        return 1;
    }
    catch_unwind(AssertUnwindSafe(|| {
        u32::from(unsafe { &*(ctx.cast::<State>()) }.context.check().is_err())
    }))
    .unwrap_or(1)
}
unsafe extern "C" fn log(ctx: *mut c_void, text: *const u8, length: u64) -> CeStatus {
    unsafe {
        invoke(ctx, |s| {
            s.context.log(string(text, length)?);
            Ok(length)
        })
    }
}

pub fn run_in_process(dll: &Path, context: ScriptContext) -> Result<i32> {
    match crate::invoke_dll(
        dll,
        &crate::DllInvocation::Cer,
        crate::NativeContext::from_script(context),
    )? {
        crate::DllResult::Cer { return_code } => Ok(return_code),
        _ => unreachable!("CER invocation returned a C export result"),
    }
}

pub(crate) fn run_cer(library: &libloading::Library, context: ScriptContext) -> Result<i32> {
    context.check()?;
    let table = context
        .table
        .lock()
        .map_err(|_| invalid("table lock"))?
        .clone();
    let context = ScriptContext {
        table: std::sync::Arc::new(Mutex::new(table)),
        ..context
    };
    let mut state = State {
        responses: Mutex::default(),
        context,
        scans: Mutex::default(),
        next: AtomicU64::new(1),
    };
    let api = CeApiV1 {
        abi_version: ABI_VERSION,
        struct_size: std::mem::size_of::<CeApiV1>() as u32,
        pointer_width: state.context.memory.pointer_width() as u32,
        reserved: 0,
        context: (&mut state as *mut State).cast(),
        read,
        write,
        read_many,
        write_many,
        resolve,
        scan_begin,
        scan_next,
        scan_page,
        scan_close,
        should_stop,
        log,
    };
    // Native scripts are trusted code. The library and state outlive the entry invocation;
    // scripts must join their own threads before returning and must not retain API pointers.
    unsafe {
        let version: libloading::Symbol<unsafe extern "C" fn() -> u32> = library
            .get(b"ce_script_abi_version\0")
            .map_err(|e| Error::Script(e.to_string()))?;
        let code = match version() {
            1 => {
                let entry: libloading::Symbol<unsafe extern "C" fn(*const CeApiV1) -> i32> =
                    library
                        .get(b"ce_script_main\0")
                        .map_err(|e| Error::Script(e.to_string()))?;
                entry(&api)
            }
            2 => {
                let mut base = api;
                base.abi_version = 2;
                base.struct_size = std::mem::size_of::<CeApiV2>() as u32;
                let api = CeApiV2 {
                    base,
                    snapshot_capture,
                };
                let entry: libloading::Symbol<unsafe extern "C" fn(*const CeApiV2) -> i32> =
                    library
                        .get(b"ce_script_main\0")
                        .map_err(|e| Error::Script(e.to_string()))?;
                entry(&api)
            }
            3 => {
                let mut base = api;
                base.abi_version = 3;
                base.struct_size = std::mem::size_of::<CeApiV3>() as u32;
                let api = CeApiV3 {
                    base: CeApiV2 {
                        base,
                        snapshot_capture,
                    },
                    control: v3::control,
                    response_read: v3::response_read,
                    response_close: v3::response_close,
                    scan_raw_page: v3::scan_raw_page,
                };
                let entry: libloading::Symbol<unsafe extern "C" fn(*const CeApiV3) -> i32> =
                    library
                        .get(b"ce_script_main\0")
                        .map_err(|e| Error::Script(e.to_string()))?;
                entry(&api)
            }
            _ => return Err(Error::Script("C++ script ABI version mismatch".into())),
        };
        state.context.check()?;
        if code != 0 {
            return Err(Error::Script(format!("C++ script returned {code}")));
        }
        Ok(code)
    }
}

unsafe extern "C" fn snapshot_capture(
    ctx: *mut c_void,
    spec: *const CeSnapshotSpec,
    result: *mut CeSnapshotResult,
) -> CeStatus {
    unsafe {
        invoke(ctx, |state| {
            if spec.is_null() || result.is_null() {
                return Err(invalid("null snapshot specification or result"));
            }
            let spec = &*spec;
            if spec.struct_size < std::mem::size_of::<CeSnapshotSpec>() as u32
                || (*result).struct_size < std::mem::size_of::<CeSnapshotResult>() as u32
                || spec.reserved != 0
            {
                return Err(invalid(
                    "snapshot ABI struct size or reserved field mismatch",
                ));
            }
            let request: SnapshotRequest =
                serde_json::from_str(&string(spec.request_json, spec.request_length)?)
                    .map_err(|e| invalid(e.to_string()))?;
            let seed = if spec.scan_handle == 0 {
                None
            } else {
                if !matches!(request.source, SnapshotSource::CurrentScan) {
                    return Err(invalid("scan handle requires current-scan source"));
                }
                Some(
                    state
                        .scans
                        .lock()
                        .map_err(|_| invalid("scan lock"))?
                        .get(&spec.scan_handle)
                        .ok_or_else(|| invalid("unknown scan handle"))?
                        .view()?,
                )
            };
            let report =
                capture_snapshot(&state.context, &request, seed, &SnapshotProgress::default())?;
            *result = CeSnapshotResult {
                struct_size: std::mem::size_of::<CeSnapshotResult>() as u32,
                complete: u32::from(report.complete),
                frames_written: report.frames_written,
                total_frames: report.total_frames,
                records: report.last.records,
                valid_records: report.last.valid_records,
                matching_records: report.last.matching_records,
            };
            Ok(report.frames_written)
        })
    }
}
