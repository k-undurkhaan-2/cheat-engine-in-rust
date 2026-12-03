use crate::{
    Error, MemoryAccess, MemoryRegion, ModuleInfo, PageProtection, ProcessInfo, ProtectionRegion,
    Result, Win32RegionMetadata, checked_range, invalid,
};
use std::{
    ffi::c_void,
    mem::{size_of, zeroed},
    ptr::null_mut,
};
use windows_sys::Win32::{
    Foundation::*,
    System::{
        Diagnostics::{Debug::*, ToolHelp::*},
        Memory::*,
        Threading::*,
    },
};

struct Handle(HANDLE);
// Windows process handles may be used concurrently; this wrapper owns one reference.
unsafe impl Send for Handle {}
unsafe impl Sync for Handle {}
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

pub struct ProcessSession {
    handle: Handle,
    pid: u32,
    width: usize,
}
fn os_error(operation: &'static str, address: u64, transferred: usize) -> Error {
    Error::Memory {
        operation,
        address,
        code: unsafe { GetLastError() },
        transferred,
    }
}
fn wide_string(value: &[u16]) -> String {
    String::from_utf16_lossy(&value[..value.iter().position(|v| *v == 0).unwrap_or(value.len())])
}
impl ProcessSession {
    pub fn open(pid: u32) -> Result<Self> {
        let handle = unsafe {
            OpenProcess(
                PROCESS_QUERY_INFORMATION
                    | PROCESS_VM_READ
                    | PROCESS_VM_WRITE
                    | PROCESS_VM_OPERATION
                    | PROCESS_SYNCHRONIZE,
                0,
                pid,
            )
        };
        if handle.is_null() {
            return Err(os_error("OpenProcess", 0, 0));
        }
        // SAFETY: OpenProcess returned a newly owned process handle.
        unsafe { Self::from_owned_handle(handle as u64) }
    }
    /// Takes ownership of a process handle duplicated into the current process.
    ///
    /// # Safety
    /// `raw` must be a valid, exclusively owned process handle with query and memory rights.
    pub unsafe fn from_owned_handle(raw: u64) -> Result<Self> {
        let handle = Handle(raw as HANDLE);
        let pid = unsafe { GetProcessId(handle.0) };
        if pid == 0 {
            return Err(os_error("GetProcessId", 0, 0));
        }
        let mut wow = 0;
        if unsafe { IsWow64Process(handle.0, &mut wow) } == 0 {
            return Err(os_error("IsWow64Process", 0, 0));
        }
        Ok(Self {
            handle,
            pid,
            width: if wow != 0 { 4 } else { 8 },
        })
    }
    pub fn list() -> Result<Vec<ProcessInfo>> {
        let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if raw == INVALID_HANDLE_VALUE {
            return Err(os_error("process snapshot", 0, 0));
        }
        let handle = Handle(raw);
        let mut entry: PROCESSENTRY32W = unsafe { zeroed() };
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut output = Vec::new();
        let mut ok = unsafe { Process32FirstW(handle.0, &mut entry) };
        while ok != 0 {
            output.push(ProcessInfo {
                pid: entry.th32ProcessID,
                name: wide_string(&entry.szExeFile),
            });
            ok = unsafe { Process32NextW(handle.0, &mut entry) };
        }
        output.sort_by_key(|p| p.pid);
        Ok(output)
    }
}

impl MemoryAccess for ProcessSession {
    fn allocate(&self, size: usize, near: Option<u64>, protection: PageProtection) -> Result<u64> {
        if size == 0 {
            return Err(invalid("allocation size must be positive"));
        }
        let size = size
            .checked_add(4095)
            .ok_or_else(|| invalid("allocation size overflow"))?
            & !4095;
        let maximum = if self.width == 4 {
            1_u64 << 32
        } else {
            0x0000_8000_0000_0000
        };
        if size as u64 >= maximum {
            return Err(invalid("allocation exceeds target address space"));
        }
        if let Some(near) = near {
            checked_range(self, near, 1)?;
            let low = near.saturating_sub(0x7fff_0000).max(0x10000);
            let high = near.saturating_add(0x7fff_0000).min(maximum);
            let mut cursor = low;
            let mut candidates = Vec::new();
            while cursor < high {
                let mut info: MEMORY_BASIC_INFORMATION = unsafe { zeroed() };
                if unsafe {
                    VirtualQueryEx(
                        self.handle.0,
                        cursor as *const c_void,
                        &mut info,
                        size_of::<MEMORY_BASIC_INFORMATION>(),
                    )
                } == 0
                {
                    return Err(os_error("VirtualQueryEx allocation", cursor, 0));
                }
                let end = (info.BaseAddress as u64).saturating_add(info.RegionSize as u64);
                if end <= cursor {
                    return Err(invalid("non-progressing allocation query"));
                }
                let start = (cursor.max(info.BaseAddress as u64) + 65535) & !65535;
                let last = end.min(high).saturating_sub(size as u64) & !65535;
                if info.State == MEM_FREE && start <= last && start + size as u64 <= end.min(high) {
                    candidates.push((near & !65535).clamp(start, last));
                }
                cursor = end;
            }
            candidates.sort_unstable_by_key(|address| address.abs_diff(near));
            for address in candidates {
                let result = unsafe {
                    VirtualAllocEx(
                        self.handle.0,
                        address as *const c_void,
                        size,
                        MEM_RESERVE | MEM_COMMIT,
                        protection.0,
                    )
                };
                if !result.is_null() {
                    return Ok(result as u64);
                }
            }
            return Err(invalid("no free allocation within signed-rel32 reach"));
        }
        let result = unsafe {
            VirtualAllocEx(
                self.handle.0,
                std::ptr::null(),
                size,
                MEM_RESERVE | MEM_COMMIT,
                protection.0,
            )
        };
        if result.is_null() {
            return Err(os_error("VirtualAllocEx", 0, 0));
        }
        if result as u64 >= maximum || (result as u64).saturating_add(size as u64) > maximum {
            unsafe {
                VirtualFreeEx(self.handle.0, result, 0, MEM_RELEASE);
            }
            return Err(invalid("allocation exceeds target address space"));
        }
        Ok(result as u64)
    }
    fn release(&self, base: u64) -> Result<()> {
        checked_range(self, base, 1)?;
        if unsafe { VirtualFreeEx(self.handle.0, base as *mut c_void, 0, MEM_RELEASE) } == 0 {
            return Err(os_error("VirtualFreeEx", base, 0));
        }
        Ok(())
    }
    fn protection(&self, address: u64) -> Result<ProtectionRegion> {
        checked_range(self, address, 1)?;
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { zeroed() };
        if unsafe {
            VirtualQueryEx(
                self.handle.0,
                address as *const c_void,
                &mut info,
                size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        } == 0
        {
            return Err(os_error("VirtualQueryEx protection", address, 0));
        }
        if info.State != MEM_COMMIT {
            return Err(invalid("page is not committed"));
        }
        Ok(ProtectionRegion {
            base: info.BaseAddress as u64,
            size: info.RegionSize as u64,
            protection: PageProtection(info.Protect),
        })
    }
    fn protect(&self, address: u64, size: usize, protection: PageProtection) -> Result<()> {
        checked_range(self, address, size)?;
        if size == 0 {
            return Err(invalid("empty protection range"));
        }
        let mut old = 0;
        if unsafe {
            VirtualProtectEx(
                self.handle.0,
                address as *const c_void,
                size,
                protection.0,
                &mut old,
            )
        } == 0
        {
            return Err(os_error("VirtualProtectEx", address, 0));
        }
        Ok(())
    }
    fn flush_instructions(&self, address: u64, size: usize) -> Result<()> {
        checked_range(self, address, size)?;
        if unsafe { FlushInstructionCache(self.handle.0, address as *const c_void, size) } == 0 {
            return Err(os_error("FlushInstructionCache", address, 0));
        }
        Ok(())
    }
    fn creation_time(&self) -> Result<u64> {
        unsafe {
            let mut creation: FILETIME = std::mem::zeroed();
            let mut exit = std::mem::zeroed();
            let mut kernel = std::mem::zeroed();
            let mut user = std::mem::zeroed();
            if GetProcessTimes(
                self.handle.0,
                &mut creation,
                &mut exit,
                &mut kernel,
                &mut user,
            ) == 0
            {
                return Err(os_error("GetProcessTimes", 0, 0));
            }
            Ok(((creation.dwHighDateTime as u64) << 32) | creation.dwLowDateTime as u64)
        }
    }
    fn pid(&self) -> u32 {
        self.pid
    }
    fn pointer_width(&self) -> usize {
        self.width
    }
    fn is_alive(&self) -> bool {
        unsafe { WaitForSingleObject(self.handle.0, 0) == WAIT_TIMEOUT }
    }
    fn duplicate_into(&self, pid: u32) -> Result<u64> {
        let raw = unsafe { OpenProcess(PROCESS_DUP_HANDLE, 0, pid) };
        if raw.is_null() {
            return Err(os_error("open script host", 0, 0));
        }
        let host = Handle(raw);
        let mut duplicated = null_mut();
        if unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                self.handle.0,
                host.0,
                &mut duplicated,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            )
        } == 0
        {
            return Err(os_error("duplicate target handle", 0, 0));
        }
        Ok(duplicated as u64)
    }
    fn query_region(&self, address: u64) -> Result<MemoryRegion> {
        if !self.is_alive() {
            return Err(Error::ProcessExited);
        }
        checked_range(self, address, 1)?;
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { zeroed() };
        let returned = unsafe {
            VirtualQueryEx(
                self.handle.0,
                address as *const c_void,
                &mut info,
                size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        if returned == 0 {
            let error = os_error("VirtualQueryEx", address, 0);
            if !self.is_alive() {
                return Err(Error::ProcessExited);
            }
            return Err(error);
        }
        decode_region_information(info, returned, address, self.width)
    }

    fn regions(&self) -> Result<Vec<MemoryRegion>> {
        let mut address = 0_u64;
        let maximum = if self.width == 4 {
            1_u64 << 32
        } else {
            0x0000_8000_0000_0000
        };
        let mut output = Vec::new();
        while address < maximum {
            let region = match self.query_region(address) {
                Ok(region) => region,
                Err(Error::Memory {
                    code: ERROR_INVALID_PARAMETER,
                    ..
                }) => break,
                Err(error) => return Err(error),
            };
            address = region.base + region.size;
            if region.win32.is_some_and(|raw| raw.state == MEM_COMMIT) {
                output.push(region);
            }
        }
        Ok(output)
    }
    fn modules(&self) -> Result<Vec<ModuleInfo>> {
        let mut raw = INVALID_HANDLE_VALUE;
        // Keep both flags: some Windows hosts return an empty enumeration for
        // SNAPMODULE32 alone. Normalize the combined WOW64 list below.
        let flags = TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32;
        for _ in 0..8 {
            raw = unsafe { CreateToolhelp32Snapshot(flags, self.pid) };
            if raw != INVALID_HANDLE_VALUE || unsafe { GetLastError() } != ERROR_BAD_LENGTH {
                break;
            }
        }
        if raw == INVALID_HANDLE_VALUE {
            return Err(os_error("module snapshot", 0, 0));
        }
        let handle = Handle(raw);
        let mut entry: MODULEENTRY32W = unsafe { zeroed() };
        entry.dwSize = size_of::<MODULEENTRY32W>() as u32;
        let mut output = Vec::new();
        let mut ok = unsafe { Module32FirstW(handle.0, &mut entry) };
        while ok != 0 {
            output.push(ModuleInfo {
                name: wide_string(&entry.szModule),
                base: entry.modBaseAddr as u64,
                size: entry.modBaseSize as u64,
            });
            ok = unsafe { Module32NextW(handle.0, &mut entry) };
        }
        let mut seen = std::collections::BTreeSet::new();
        output.retain(|module| {
            (self.pointer_width() != 4 || module.base <= u32::MAX as u64)
                && seen.insert((module.base, module.size, module.name.to_ascii_lowercase()))
        });
        Ok(output)
    }
    fn read_into(&self, address: u64, buffer: &mut [u8]) -> Result<usize> {
        checked_range(self, address, buffer.len())?;
        if buffer.is_empty() {
            return Ok(0);
        }
        let mut transferred = 0;
        if unsafe {
            ReadProcessMemory(
                self.handle.0,
                address as *const c_void,
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                &mut transferred,
            )
        } == 0
        {
            let error = os_error("ReadProcessMemory", address, transferred);
            return Err(if self.is_alive() {
                error
            } else {
                Error::ProcessExited
            });
        }
        Ok(transferred)
    }
    fn write(&self, address: u64, data: &[u8]) -> Result<usize> {
        checked_range(self, address, data.len())?;
        if data.is_empty() {
            return Ok(0);
        }
        let mut transferred = 0;
        if unsafe {
            WriteProcessMemory(
                self.handle.0,
                address as *const c_void,
                data.as_ptr().cast(),
                data.len(),
                &mut transferred,
            )
        } == 0
        {
            let error = os_error("WriteProcessMemory", address, transferred);
            return Err(if self.is_alive() {
                error
            } else {
                Error::ProcessExited
            });
        }
        Ok(transferred)
    }
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct ResourceUsage {
    pub cpu_seconds: f64,
    pub peak_working_set: u64,
    pub private_bytes: u64,
}
pub fn resource_usage() -> ResourceUsage {
    use windows_sys::Win32::System::ProcessStatus::*;
    unsafe {
        let mut counters: PROCESS_MEMORY_COUNTERS_EX = zeroed();
        counters.cb = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            (&mut counters as *mut PROCESS_MEMORY_COUNTERS_EX).cast(),
            counters.cb,
        );
        let mut creation = zeroed();
        let mut exit = zeroed();
        let mut kernel: FILETIME = zeroed();
        let mut user: FILETIME = zeroed();
        GetProcessTimes(
            GetCurrentProcess(),
            &mut creation,
            &mut exit,
            &mut kernel,
            &mut user,
        );
        let ticks = |t: FILETIME| ((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64;
        ResourceUsage {
            cpu_seconds: (ticks(kernel) + ticks(user)) as f64 / 10_000_000.0,
            peak_working_set: counters.PeakWorkingSetSize as u64,
            private_bytes: counters.PrivateUsage as u64,
        }
    }
}

pub fn suppress_fault_dialogs() {
    // Keep a crashing isolated worker noninteractive so the parent can report its exit.
    unsafe {
        SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX);
    }
}

/// Returns the machine-wide monotonic counter and ticks per second.
/// Counter values can be compared between the parent and an isolated script host.
pub fn performance_counter() -> Result<(u64, u64)> {
    use windows_sys::Win32::System::Performance::{
        QueryPerformanceCounter, QueryPerformanceFrequency,
    };
    let mut counter = 0;
    let mut frequency = 0;
    if unsafe { QueryPerformanceCounter(&mut counter) } == 0
        || unsafe { QueryPerformanceFrequency(&mut frequency) } == 0
    {
        return Err(os_error("QueryPerformanceCounter", 0, 0));
    }
    Ok((counter as u64, frequency as u64))
}

fn decode_region_information(
    info: MEMORY_BASIC_INFORMATION,
    returned: usize,
    address: u64,
    width: usize,
) -> Result<MemoryRegion> {
    if returned != size_of::<MEMORY_BASIC_INFORMATION>() {
        return Err(invalid(
            "VirtualQueryEx returned a short information structure",
        ));
    }
    let region = MemoryRegion::from_win32(
        info.BaseAddress as u64,
        info.RegionSize as u64,
        Win32RegionMetadata {
            state: info.State,
            protect: info.Protect,
            r#type: info.Type,
            allocation_base: info.AllocationBase as u64,
            allocation_protect: info.AllocationProtect,
            valid_fields: 0,
        },
    );
    let end = crate::validate_region(&region, width)?;
    if region.base > address || end <= address {
        return Err(invalid(
            "VirtualQueryEx returned an invalid region boundary",
        ));
    }
    Ok(region)
}

#[cfg(test)]
mod region_tests {
    use super::*;
    #[test]
    fn truncated_query_structures_are_rejected_without_decoding_fields() {
        for length in [0, 1, size_of::<MEMORY_BASIC_INFORMATION>() - 1] {
            assert!(decode_region_information(unsafe { zeroed() }, length, 0, 8).is_err());
        }
        let info = MEMORY_BASIC_INFORMATION {
            BaseAddress: 0x1000 as *mut c_void,
            RegionSize: 4096,
            State: MEM_COMMIT,
            Protect: PAGE_READWRITE | PAGE_GUARD,
            AllocationBase: 0x1000 as *mut c_void,
            AllocationProtect: PAGE_READWRITE,
            Type: MEM_PRIVATE,
            ..unsafe { zeroed() }
        };
        let region =
            decode_region_information(info, size_of::<MEMORY_BASIC_INFORMATION>(), 0x1010, 8)
                .unwrap();
        assert_eq!(region.win32.unwrap().protect, PAGE_READWRITE | PAGE_GUARD);
        assert!(!region.readable);
    }
}
