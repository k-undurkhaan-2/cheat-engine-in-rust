use ce_core::{Result, invalid};
use std::{
    ffi::c_void,
    mem::size_of,
    path::PathBuf,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{
        CloseHandle, ERROR_BAD_LENGTH, ERROR_NO_MORE_FILES, GetLastError, HANDLE,
        INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
    },
    System::{
        Diagnostics::{
            Debug::{ReadProcessMemory, WriteProcessMemory},
            ToolHelp::*,
        },
        Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAllocEx, VirtualFreeEx,
        },
        SystemServices::PROCESS_MITIGATION_BINARY_SIGNATURE_POLICY,
        Threading::*,
    },
};

pub struct Handle(pub(crate) HANDLE);
// Kernel handles are process-wide and this wrapper owns a single reference.
unsafe impl Send for Handle {}
unsafe impl Sync for Handle {}
impl Handle {
    fn new(raw: HANDLE) -> Result<Self> {
        if raw.is_null() || raw == INVALID_HANDLE_VALUE {
            Err(std::io::Error::last_os_error().into())
        } else {
            Ok(Self(raw))
        }
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

#[derive(Clone)]
pub struct Module {
    pub name: String,
    pub path: PathBuf,
    pub base: u64,
    pub size: u32,
}
pub struct Remote {
    process: Handle,
    pid: u32,
    allocations: Vec<u64>,
    pub threads_completed: usize,
}
impl Remote {
    pub(crate) fn identity(&self) -> Result<ce_core::ProcessIdentity> {
        let mut created = windows_sys::Win32::Foundation::FILETIME::default();
        let mut exited = windows_sys::Win32::Foundation::FILETIME::default();
        let mut kernel = windows_sys::Win32::Foundation::FILETIME::default();
        let mut user = windows_sys::Win32::Foundation::FILETIME::default();
        if unsafe {
            GetProcessTimes(
                self.process.0,
                &mut created,
                &mut exited,
                &mut kernel,
                &mut user,
            )
        } == 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(ce_core::ProcessIdentity {
            pid: self.pid,
            created: ((created.dwHighDateTime as u64) << 32) | created.dwLowDateTime as u64,
        })
    }
    pub(crate) fn named_exports(&self, module: &Module) -> Result<Vec<(String, u64)>> {
        let names = export_names(module, &|address, length| self.read(address, length))?;
        let mut modules = self.modules()?;
        modules.retain(|item| {
            item.base == module.base || !item.name.eq_ignore_ascii_case(&module.name)
        });
        let mut result = Vec::new();
        for name in names {
            // A forwarder whose destination is not loaded is not a callable export.
            if let Ok(address) = resolve(&modules, &module.name, &name, 0, &|address, length| {
                self.read(address, length)
            }) {
                result.push((name, address));
            }
        }
        Ok(result)
    }
    pub(crate) fn transfer_allocation(&mut self, address: u64) {
        self.allocations.retain(|a| *a != address);
    }
    pub fn alive(&self) -> bool {
        unsafe { WaitForSingleObject(self.process.0, 0) == WAIT_TIMEOUT }
    }
    pub(crate) fn signature_policy(&self) -> Result<u32> {
        let mut policy = PROCESS_MITIGATION_BINARY_SIGNATURE_POLICY::default();
        if unsafe {
            GetProcessMitigationPolicy(
                self.process.0,
                ProcessSignaturePolicy,
                (&mut policy as *mut PROCESS_MITIGATION_BINARY_SIGNATURE_POLICY).cast(),
                size_of::<PROCESS_MITIGATION_BINARY_SIGNATURE_POLICY>(),
            )
        } == 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(unsafe { policy.Anonymous.Flags })
    }
    pub fn begin_thread(&self, entry: u64, argument: u64) -> Result<Handle> {
        let entry = Some(unsafe {
            std::mem::transmute::<usize, unsafe extern "system" fn(*mut c_void) -> u32>(
                entry as usize,
            )
        });
        Handle::new(unsafe {
            CreateRemoteThread(
                self.process.0,
                std::ptr::null(),
                0,
                entry,
                argument as *const c_void,
                0,
                std::ptr::null_mut(),
            )
        })
    }
    pub fn completed(&self, thread: &Handle) -> Result<bool> {
        match unsafe { WaitForSingleObject(thread.0, 0) } {
            WAIT_OBJECT_0 => Ok(true),
            WAIT_TIMEOUT => Ok(false),
            _ => Err(std::io::Error::last_os_error().into()),
        }
    }
    pub fn exit_code(&self, thread: &Handle) -> Result<u32> {
        if !self.completed(thread)? {
            return Err(invalid("remote thread has not exited"));
        }
        let mut code = 0;
        if unsafe { GetExitCodeThread(thread.0, &mut code) } == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(code)
    }
    pub fn open(pid: u32) -> Result<Self> {
        // Separate from ProcessSession: normal scanning permissions are unchanged.
        let access = PROCESS_CREATE_THREAD
            | PROCESS_QUERY_INFORMATION
            | PROCESS_VM_OPERATION
            | PROCESS_VM_READ
            | PROCESS_VM_WRITE
            | PROCESS_SYNCHRONIZE;
        let process = Handle::new(unsafe { OpenProcess(access, 0, pid) })?;
        let mut machine = 0u16;
        let mut native = 0u16;
        if unsafe { IsWow64Process2(process.0, &mut machine, &mut native) } == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        if machine != 0 || native != 0x8664 {
            return Err(invalid("injected target must be native x64"));
        }
        Ok(Self {
            process,
            pid,
            allocations: Vec::new(),
            threads_completed: 0,
        })
    }
    pub fn read(&self, address: u64, length: usize) -> Result<Vec<u8>> {
        let mut bytes = vec![0; length];
        let mut got = 0;
        if unsafe {
            ReadProcessMemory(
                self.process.0,
                address as *const c_void,
                bytes.as_mut_ptr().cast(),
                length,
                &mut got,
            )
        } == 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
        if got != length {
            return Err(invalid("short remote read"));
        }
        Ok(bytes)
    }
    pub fn allocate(&mut self, bytes: &[u8]) -> Result<u64> {
        let pointer = unsafe {
            VirtualAllocEx(
                self.process.0,
                std::ptr::null(),
                bytes.len(),
                MEM_COMMIT | MEM_RESERVE,
                PAGE_READWRITE,
            )
        };
        if pointer.is_null() {
            return Err(std::io::Error::last_os_error().into());
        }
        let address = pointer as u64;
        self.allocations.push(address);
        let mut written = 0;
        if unsafe {
            WriteProcessMemory(
                self.process.0,
                pointer,
                bytes.as_ptr().cast(),
                bytes.len(),
                &mut written,
            )
        } == 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
        if written != bytes.len() {
            return Err(invalid("short remote write"));
        }
        Ok(address)
    }
    pub fn thread(&mut self, entry: u64, argument: u64, timeout: Duration) -> Result<u32> {
        // The entry is resolved from this target's PE exports, never a local absolute address.
        let entry = Some(unsafe {
            std::mem::transmute::<usize, unsafe extern "system" fn(*mut c_void) -> u32>(
                entry as usize,
            )
        });
        let thread = Handle::new(unsafe {
            CreateRemoteThread(
                self.process.0,
                std::ptr::null(),
                0,
                entry,
                argument as *const c_void,
                0,
                std::ptr::null_mut(),
            )
        })?;
        let started = Instant::now();
        loop {
            if unsafe { WaitForSingleObject(self.process.0, 0) } == WAIT_OBJECT_0 {
                return Err(invalid("target exited during remote call"));
            }
            match unsafe { WaitForSingleObject(thread.0, 10) } {
                WAIT_OBJECT_0 => break,
                WAIT_TIMEOUT if started.elapsed() < timeout => (),
                WAIT_TIMEOUT => {
                    return Err(invalid(
                        "remote thread timed out; allocations retained until owned target exits",
                    ));
                }
                _ => return Err(std::io::Error::last_os_error().into()),
            }
        }
        if unsafe { WaitForSingleObject(self.process.0, 0) } == WAIT_OBJECT_0 {
            return Err(invalid("target exited during remote call"));
        }
        self.threads_completed += 1;
        let mut code = 0;
        if unsafe { GetExitCodeThread(thread.0, &mut code) } == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(code)
    }
    /// Only called after every remote thread has finished and the probe has unloaded.
    pub fn release(&mut self) -> Result<usize> {
        let count = self.allocations.len();
        while let Some(address) = self.allocations.last().copied() {
            if unsafe { VirtualFreeEx(self.process.0, address as *mut c_void, 0, MEM_RELEASE) } == 0
            {
                return Err(std::io::Error::last_os_error().into());
            }
            self.allocations.pop();
        }
        Ok(count)
    }
    // Intentionally no allocation-freeing Drop: a timed-out thread may still use them.
    // The prototype always terminates/reaps its own target on every error instead.
    pub fn modules(&self) -> Result<Vec<Module>> {
        let started = Instant::now();
        let snapshot = loop {
            let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPMODULE, self.pid) };
            if raw != INVALID_HANDLE_VALUE {
                break Handle::new(raw)?;
            }
            if unsafe { GetLastError() } != ERROR_BAD_LENGTH
                || started.elapsed() > Duration::from_secs(2)
            {
                return Err(std::io::Error::last_os_error().into());
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        let mut entry = MODULEENTRY32W {
            dwSize: size_of::<MODULEENTRY32W>() as u32,
            ..Default::default()
        };
        if unsafe { Module32FirstW(snapshot.0, &mut entry) } == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let mut modules = Vec::new();
        loop {
            modules.push(Module {
                name: wide(&entry.szModule),
                path: PathBuf::from(wide(&entry.szExePath)),
                base: entry.modBaseAddr as u64,
                size: entry.modBaseSize,
            });
            if unsafe { Module32NextW(snapshot.0, &mut entry) } == 0 {
                if unsafe { GetLastError() } != ERROR_NO_MORE_FILES {
                    return Err(std::io::Error::last_os_error().into());
                }
                break;
            }
        }
        Ok(modules)
    }
    pub fn resolve(&self, module: &str, export: &str) -> Result<u64> {
        resolve(&self.modules()?, module, export, 0, &|address, length| {
            self.read(address, length)
        })
    }
    pub fn resolve_at(&self, base: u64, export: &str) -> Result<u64> {
        let mut modules = self.modules()?;
        let name = modules
            .iter()
            .find(|m| m.base == base)
            .ok_or_else(|| invalid("target module base not found"))?
            .name
            .clone();
        modules.retain(|m| m.base == base || !m.name.eq_ignore_ascii_case(&name));
        resolve(&modules, &name, export, 0, &|address, length| {
            self.read(address, length)
        })
    }
}
fn wide(bytes: &[u16]) -> String {
    String::from_utf16_lossy(&bytes[..bytes.iter().position(|v| *v == 0).unwrap_or(bytes.len())])
}
fn u16_at(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes(bytes[offset..offset + 2].try_into().unwrap())
}
fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

fn export_names(
    module: &Module,
    read: &impl Fn(u64, usize) -> Result<Vec<u8>>,
) -> Result<Vec<String>> {
    let bytes = |rva: u32, length: usize| -> Result<Vec<u8>> {
        if (rva as u64)
            .checked_add(length as u64)
            .is_none_or(|end| end > module.size as u64)
        {
            return Err(invalid("export RVA outside target module"));
        }
        let address = module
            .base
            .checked_add(rva as u64)
            .ok_or_else(|| invalid("export address overflow"))?;
        let data = read(address, length)?;
        if data.len() != length {
            return Err(invalid("short export read"));
        }
        Ok(data)
    };
    let dos = bytes(0, 64)?;
    if &dos[..2] != b"MZ" {
        return Err(invalid("target module has invalid DOS header"));
    }
    let pe = bytes(u32_at(&dos, 60), 144)?;
    if &pe[..4] != b"PE\0\0"
        || u16_at(&pe, 4) != 0x8664
        || u16_at(&pe, 24) != 0x20b
        || u16_at(&pe, 20) < 120
    {
        return Err(invalid("target module has invalid x64 export header"));
    }
    if u32_at(&pe, 132) == 0 || u32_at(&pe, 136) == 0 {
        return Ok(Vec::new());
    }
    let rva = u32_at(&pe, 136);
    let size = u32_at(&pe, 140);
    if size < 40 || (rva as u64) + (size as u64) > module.size as u64 {
        return Err(invalid("export directory bounds"));
    }
    let directory = bytes(rva, 40)?;
    let count = u32_at(&directory, 24) as usize;
    if count > 1_000_000 {
        return Err(invalid("invalid export count"));
    }
    let table = bytes(u32_at(&directory, 32), count * 4)?;
    let mut names = Vec::new();
    for i in 0..count {
        let rva = u32_at(&table, i * 4);
        let length = module
            .size
            .checked_sub(rva)
            .ok_or_else(|| invalid("export name bounds"))?
            .min(1024) as usize;
        let name = bytes(rva, length)?;
        let end = name
            .iter()
            .position(|b| *b == 0)
            .ok_or_else(|| invalid("unterminated export name"))?;
        names.push(String::from_utf8(name[..end].to_vec()).map_err(|e| invalid(e.to_string()))?);
    }
    Ok(names)
}

// Read export tables from target memory with image-relative bounds. Forwarders
// may name another module's export or #ordinal; bounded recursion rejects cycles.
fn resolve(
    modules: &[Module],
    name: &str,
    export: &str,
    depth: u8,
    read: &impl Fn(u64, usize) -> Result<Vec<u8>>,
) -> Result<u64> {
    if depth >= 16 {
        return Err(invalid("export forwarder cycle or depth limit"));
    }
    let module = modules
        .iter()
        .find(|m| m.name.eq_ignore_ascii_case(name))
        .ok_or_else(|| invalid(format!("forwarded module {name:?} is not loaded in target")))?;
    let bytes = |rva: u32, length: usize| -> Result<Vec<u8>> {
        if (rva as u64)
            .checked_add(length as u64)
            .is_none_or(|end| end > module.size as u64)
        {
            return Err(invalid("export RVA outside target module"));
        }
        let address = module
            .base
            .checked_add(rva as u64)
            .ok_or_else(|| invalid("export address overflow"))?;
        let data = read(address, length)?;
        if data.len() != length {
            return Err(invalid("short export read"));
        }
        Ok(data)
    };
    let string = |rva: u32, limit: u32| -> Result<String> {
        let mut text = Vec::new();
        for i in 0..limit.min(1024) {
            let b = bytes(
                rva.checked_add(i)
                    .ok_or_else(|| invalid("string RVA overflow"))?,
                1,
            )?[0];
            if b == 0 {
                return String::from_utf8(text).map_err(|e| invalid(e.to_string()));
            }
            text.push(b);
        }
        Err(invalid("unterminated export string"))
    };
    let dos = bytes(0, 64)?;
    if &dos[..2] != b"MZ" {
        return Err(invalid("target module has invalid DOS header"));
    }
    let pe = bytes(u32_at(&dos, 60), 144)?;
    if &pe[..4] != b"PE\0\0"
        || u16_at(&pe, 4) != 0x8664
        || u16_at(&pe, 24) != 0x20b
        || u16_at(&pe, 20) < 120
        || u32_at(&pe, 132) == 0
    {
        return Err(invalid("target module has invalid x64 export header"));
    }
    let rva = u32_at(&pe, 136);
    let length = u32_at(&pe, 140);
    let end = rva
        .checked_add(length)
        .filter(|end| *end <= module.size)
        .ok_or_else(|| invalid("export directory bounds"))?;
    if rva == 0 || length < 40 {
        return Err(invalid("target module has no export directory"));
    }
    let directory = bytes(rva, 40)?;
    let base_ordinal = u32_at(&directory, 16);
    let functions = u32_at(&directory, 20);
    let names = u32_at(&directory, 24);
    if functions == 0 || functions > 1_000_000 || names > 1_000_000 {
        return Err(invalid("invalid export count"));
    }
    let index = if let Some(ordinal) = export.strip_prefix('#') {
        ordinal
            .parse::<u32>()
            .ok()
            .and_then(|n| n.checked_sub(base_ordinal))
            .filter(|n| *n < functions)
    } else {
        let name_table = bytes(u32_at(&directory, 32), names as usize * 4)?;
        let ordinals = bytes(u32_at(&directory, 36), names as usize * 2)?;
        let mut found = None;
        for i in 0..names as usize {
            if string(u32_at(&name_table, i * 4), 1024)? == export {
                found = Some(u16_at(&ordinals, i * 2) as u32);
                break;
            }
        }
        found.filter(|n| *n < functions)
    }
    .ok_or_else(|| invalid(format!("export {name}!{export} is missing")))?;
    let slot = u32_at(&directory, 28)
        .checked_add(index * 4)
        .ok_or_else(|| invalid("export slot overflow"))?;
    let function = u32_at(&bytes(slot, 4)?, 0);
    if function >= rva && function < end {
        let forwarder = string(function, end - function)?;
        let (next, symbol) = forwarder
            .rsplit_once('.')
            .ok_or_else(|| invalid("invalid export forwarder"))?;
        let next = if next.to_ascii_lowercase().ends_with(".dll") {
            next.to_owned()
        } else {
            format!("{next}.dll")
        };
        resolve(modules, &next, symbol, depth + 1, read)
    } else if function == 0 || function >= module.size {
        Err(invalid("export function outside target module"))
    } else {
        Ok(module.base + function as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn image(forwarder: Option<&str>) -> Vec<u8> {
        let mut b = vec![0u8; 1024];
        b[..2].copy_from_slice(b"MZ");
        b[60..64].copy_from_slice(&64u32.to_le_bytes());
        b[64..68].copy_from_slice(b"PE\0\0");
        b[68..70].copy_from_slice(&0x8664u16.to_le_bytes());
        b[84..86].copy_from_slice(&240u16.to_le_bytes());
        b[88..90].copy_from_slice(&0x20bu16.to_le_bytes());
        for (offset, value) in [
            (196, 16u32),
            (200, 256),
            (204, 200),
            (272, 1),
            (276, 1),
            (280, 1),
            (284, 300),
            (288, 304),
            (292, 308),
            (300, if forwarder.is_some() { 360 } else { 768 }),
            (304, 320),
        ] {
            b[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        b[320..325].copy_from_slice(b"test\0");
        if let Some(s) = forwarder {
            b[360..360 + s.len()].copy_from_slice(s.as_bytes());
        }
        b
    }
    #[test]
    fn export_name_enumeration_checks_target_image_bounds() {
        let module = Module {
            name: "fixture.dll".into(),
            path: PathBuf::new(),
            base: 0x1_8000_0000,
            size: 1024,
        };
        let original = image(None);
        let read = |address: u64, length: usize| {
            let offset = (address - module.base) as usize;
            Ok(original[offset..offset + length].to_vec())
        };
        assert_eq!(export_names(&module, &read).unwrap(), vec!["test"]);
        for (offset, value) in [(280, 1_000_001u32), (288, 1023), (304, 1024)] {
            let mut broken = original.clone();
            broken[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
            assert!(
                export_names(&module, &|address, length| {
                    let offset = (address - module.base) as usize;
                    Ok(broken[offset..offset + length].to_vec())
                })
                .is_err()
            );
        }
        assert!(export_names(&module, &|_, _| Ok(Vec::new())).is_err());
    }
    #[test]
    fn target_export_resolution_handles_forwarders_ordinals_and_cycles() {
        let modules = vec![
            Module {
                name: "a.dll".into(),
                path: PathBuf::new(),
                base: 0x10000,
                size: 1024,
            },
            Module {
                name: "b.dll".into(),
                path: PathBuf::new(),
                base: 0x20000,
                size: 1024,
            },
        ];
        for forwarder in ["b.test", "b.#1"] {
            let a = image(Some(forwarder));
            let b = image(None);
            let read = |address: u64, len: usize| {
                let data = if address < 0x20000 { &a } else { &b };
                let offset = (address & 0xffff) as usize;
                Ok(data[offset..offset + len].to_vec())
            };
            assert_eq!(
                resolve(&modules, "a.dll", "test", 0, &read).unwrap(),
                0x20300
            );
            assert!(resolve(&modules, "a.dll", "missing", 0, &read).is_err());
        }
        let a = image(Some("a.test"));
        assert!(
            resolve(&modules, "a.dll", "test", 0, &|address, len| Ok(
                a[(address - 0x10000) as usize..(address - 0x10000) as usize + len].to_vec()
            ))
            .is_err()
        );
    }
}
