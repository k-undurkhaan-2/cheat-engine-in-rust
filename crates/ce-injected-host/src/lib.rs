//! Explicit target-resident service entry. No work is performed under the loader lock.
#[cfg(all(windows, target_arch = "x86_64"))]
use windows_sys::Win32::System::{LibraryLoader::*, Memory::*};

#[cfg(all(windows, target_arch = "x86_64"))]
unsafe extern "C" {
    fn cer_supervise(
        block: *mut std::ffi::c_void,
        service: unsafe extern "system" fn(*mut std::ffi::c_void) -> u32,
    ) -> !;
}

/// Starts an authenticated CER service on the controller-created remote thread.
///
/// # Safety
/// `block` must be a readable VirtualAlloc allocation containing a little-endian
/// u32 length followed by at most 64 KiB of InjectedBootstrap JSON. Ownership of
/// that allocation and one LoadLibrary reference transfers to this entry point.
#[cfg(all(windows, target_arch = "x86_64"))]
#[unsafe(no_mangle)]
pub unsafe extern "system" fn cer_injected_start(block: *mut std::ffi::c_void) -> u32 {
    // No Rust runtime work or thread-local state is initialized on the supervisor.
    unsafe { cer_supervise(block, service_thread) }
}

#[cfg(all(windows, target_arch = "x86_64"))]
unsafe extern "system" fn service_thread(block: *mut std::ffi::c_void) -> u32 {
    let mut module = std::ptr::null_mut();
    if unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            cer_injected_start as *const () as *const u16,
            &mut module,
        )
    } == 0
    {
        return 1;
    }
    std::panic::catch_unwind(|| unsafe { run(block, module as u64) })
        .map_or(2, |result| if result.is_ok() { 0 } else { 1 })
}

#[cfg(all(windows, target_arch = "x86_64"))]
unsafe fn run(block: *mut std::ffi::c_void, module: u64) -> ce_core::Result<()> {
    if block.is_null() {
        return Err(ce_core::invalid("null bootstrap"));
    }
    let length = unsafe { std::ptr::read_unaligned(block.cast::<u32>()) } as usize;
    if length > 65536 {
        unsafe {
            VirtualFree(block, 0, MEM_RELEASE);
        }
        return Err(ce_core::invalid("bootstrap too large"));
    }
    let bytes = unsafe { std::slice::from_raw_parts(block.cast::<u8>().add(4), length) }.to_vec();
    unsafe {
        VirtualFree(block, 0, MEM_RELEASE);
    }
    let request: ce_native::InjectedBootstrap =
        serde_json::from_slice(&bytes).map_err(|e| ce_core::invalid(e.to_string()))?;
    if request.version != ce_native::SESSION_PROTOCOL_VERSION
        || request.module != module
        || request.target
            != ce_core::ProcessIdentity::of(&ce_core::ProcessSession::open(std::process::id())?)?
    {
        return Err(ce_core::invalid("bootstrap identity mismatch"));
    }
    ce_native::service_main(&request.pipe, &request.token, request.controller, true)
}
