use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
static MODULE_POINTER_ROOT: AtomicUsize = AtomicUsize::new(0);
struct CodePage(*mut std::ffi::c_void);
impl CodePage {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        use windows_sys::Win32::System::Memory::*;
        let page = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                4096,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_READWRITE,
            )
        };
        if page.is_null() {
            return Err(std::io::Error::last_os_error().into());
        }
        let owned = Self(page);
        // A controlled six-byte function: mov eax,7; ret, identical on x86 and x64.
        unsafe {
            std::ptr::copy_nonoverlapping([0xb8u8, 7, 0, 0, 0, 0xc3].as_ptr(), page.cast(), 6);
            // Read-only source instructions for Phase 7 relocation acceptance.
            // call +0x40; short jmp/jz +0x40; helper returns 11; memory operand reads 13.
            let bytes = std::slice::from_raw_parts_mut(page.cast::<u8>(), 4096);
            bytes[0x20..0x26].copy_from_slice(&[0xe8, 0x1b, 0, 0, 0, 0xc3]);
            bytes[0x40..0x46].copy_from_slice(&[0xb8, 11, 0, 0, 0, 0xc3]);
            bytes[0x60..0x62].copy_from_slice(&[0xeb, 0xde]);
            bytes[0x80..0x82].copy_from_slice(&[0x74, 0xbe]);
            bytes[0xa0..0xa2].copy_from_slice(&[0x8b, 0x05]);
            let operand = if cfg!(target_pointer_width = "64") {
                0x1a_u32
            } else {
                (page as usize + 0xc0) as u32
            };
            bytes[0xa2..0xa6].copy_from_slice(&operand.to_le_bytes());
            bytes[0xc0..0xc4].copy_from_slice(&13_u32.to_le_bytes());
        }
        let mut old = 0;
        if unsafe { VirtualProtect(page, 4096, PAGE_EXECUTE_READ, &mut old) } == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        if unsafe {
            windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache(
                windows_sys::Win32::System::Threading::GetCurrentProcess(),
                page,
                4096,
            )
        } == 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(owned)
    }
    fn execute(&self) -> u32 {
        let entry: unsafe extern "C" fn() -> u32 = unsafe { std::mem::transmute(self.0) };
        unsafe { entry() }
    }
}
impl Drop for CodePage {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::System::Memory::VirtualFree(
                self.0,
                0,
                windows_sys::Win32::System::Memory::MEM_RELEASE,
            );
        }
    }
}
// Controlled data-only virtual memory fixture for hosted phase 6 acceptance.
struct RegionPages(*mut std::ffi::c_void);
impl RegionPages {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        use windows_sys::Win32::System::Memory::*;
        let base = unsafe { VirtualAlloc(std::ptr::null(), 16384, MEM_RESERVE, PAGE_READWRITE) };
        if base.is_null() {
            return Err(std::io::Error::last_os_error().into());
        }
        let owned = Self(base);
        for (i, protection) in [PAGE_READWRITE, PAGE_READONLY, PAGE_NOACCESS]
            .into_iter()
            .enumerate()
        {
            if unsafe {
                VirtualAlloc(
                    base.cast::<u8>().add(i * 4096).cast(),
                    4096,
                    MEM_COMMIT,
                    protection,
                )
            }
            .is_null()
            {
                return Err(std::io::Error::last_os_error().into());
            }
        }
        unsafe {
            base.cast::<u8>().add(32).write(123);
        }
        Ok(owned)
    }
    fn change(&self, decommit: bool) -> Result<(), Box<dyn std::error::Error>> {
        use windows_sys::Win32::System::Memory::*;
        let mut old = 0;
        let ok = unsafe {
            if decommit {
                VirtualFree(self.0, 8192, MEM_DECOMMIT)
            } else {
                VirtualProtect(self.0, 4096, PAGE_READONLY, &mut old)
            }
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(())
    }
}
impl Drop for RegionPages {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::System::Memory::VirtualFree(
                self.0,
                0,
                windows_sys::Win32::System::Memory::MEM_RELEASE,
            );
        }
    }
}
use std::{
    io::{BufRead, Write},
    ptr::{read_volatile, write_volatile},
};
fn main() {
    if let Err(error) = run() {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().collect();
    // Opt-in owned-fixture execution is used exclusively by hosted runtime acceptance.
    let code = args
        .iter()
        .any(|s| s == "--aa-fixture")
        .then(CodePage::new)
        .transpose()?;
    let mut region_pages = args
        .iter()
        .any(|s| s == "--region-fixture")
        .then(RegionPages::new)
        .transpose()?;
    let size = args
        .iter()
        .position(|s| s == "--size-mib")
        .and_then(|i| args.get(i + 1))
        .map(|v| v.parse::<usize>())
        .transpose()?
        .unwrap_or(1)
        .checked_mul(1024 * 1024)
        .ok_or("size overflow")?;
    if size < 4096 {
        return Err("target requires at least one page".into());
    }
    let zero = args.iter().any(|s| s == "--zero");
    let mut data = vec![0_u8; size];
    let mut seed = 0x5eed_cafe_f00d_1234_u64;
    if !zero {
        for chunk in data.chunks_mut(8) {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            chunk.copy_from_slice(&seed.to_le_bytes()[..chunk.len()]);
        }
    }
    let base = data.as_mut_ptr();
    unsafe {
        std::ptr::copy_nonoverlapping(123456_i32.to_le_bytes().as_ptr(), base, 4);
        std::ptr::copy_nonoverlapping(1.25_f64.to_le_bytes().as_ptr(), base.add(8), 8);
        std::ptr::copy_nonoverlapping(c"CER fixture".as_ptr().cast::<u8>(), base.add(32), 12);
        for (i, v) in "Rust 中文\0".encode_utf16().enumerate() {
            std::ptr::copy_nonoverlapping(v.to_le_bytes().as_ptr(), base.add(64 + i * 2), 2);
        }
        std::ptr::copy_nonoverlapping([0xDE_u8, 0xAD, 0xB7, 0xEF].as_ptr(), base.add(127), 4);
    }
    let leaf = Box::new(base as usize);
    let root = Box::new((&*leaf as *const usize) as usize);
    MODULE_POINTER_ROOT.store((&*leaf as *const usize) as usize, Ordering::SeqCst);
    let info = json!({"pid":std::process::id(),"pointer_width":std::mem::size_of::<usize>(),"base":base as u64,"size":size,"value":base as u64,"double":unsafe{base.add(8)} as u64,"string":unsafe{base.add(32)} as u64,"wide_string":unsafe{base.add(64)} as u64,"pattern":unsafe{base.add(127)} as u64,"pointer_base":(&*root as *const usize) as u64,"module_pointer_base":(&MODULE_POINTER_ROOT as *const AtomicUsize) as u64});
    let mut info = info;
    info["code"] = json!(code.as_ref().map(|p| p.0 as u64));
    info["region_base"] = json!(region_pages.as_ref().map(|p| p.0 as u64));
    info["region_size"] = json!(16384);
    println!("{info}");
    std::io::stdout().flush()?;
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        let mut words = line.split_whitespace();
        let response = match words.next().unwrap_or("") {
            "exit" => break,
            "deny-threads" if code.is_some() => {
                deny_fixture_threads()?;
                json!({"ok": true})
            }
            "info" => info.clone(),
            "execute" => match &code {
                Some(code) => json!({"return":code.execute()}),
                None => json!({"error":"AA fixture was not enabled"}),
            },
            "region-protect" | "region-decommit" => {
                region_pages
                    .as_ref()
                    .ok_or("region fixture is not active")?
                    .change(line == "region-decommit")?;
                json!({"ok": true})
            }
            "region-release" => {
                region_pages.take();
                json!({"ok": true})
            }
            "get" => {
                let value = unsafe { read_volatile(base.cast::<i32>()) };
                json!({"value":value})
            }
            "set" => {
                let value = words.next().ok_or("missing value")?.parse::<i32>()?;
                unsafe { write_volatile(base.cast::<i32>(), value) };
                json!({"ok":true})
            }
            "mutate" => {
                for i in (0..size).step_by(4096) {
                    unsafe {
                        write_volatile(base.add(i), read_volatile(base.add(i)).wrapping_add(1));
                    }
                }
                json!({"ok":true})
            }
            _ => json!({"error":"commands: info, get, set <i32>, mutate, exit"}),
        };
        println!("{response}");
        std::io::stdout().flush()?;
    }
    std::hint::black_box((&data, &leaf, &root));
    Ok(())
}

// A test-only command changes this owned fixture's DACL, never another process.
fn deny_fixture_threads() -> Result<(), Box<dyn std::error::Error>> {
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::{Authorization::*, DACL_SECURITY_INFORMATION, SetKernelObjectSecurity},
        System::Threading::GetCurrentProcess,
    };
    let sddl: Vec<u16> = "D:(D;;0x2;;;WD)(A;;GA;;;WD)"
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let mut descriptor = std::ptr::null_mut();
    unsafe {
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            std::ptr::null_mut(),
        ) == 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
        let result =
            SetKernelObjectSecurity(GetCurrentProcess(), DACL_SECURITY_INFORMATION, descriptor);
        let error = std::io::Error::last_os_error();
        LocalFree(descriptor);
        if result == 0 {
            return Err(error.into());
        }
    }
    Ok(())
}
