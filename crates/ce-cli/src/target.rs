use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
static MODULE_POINTER_ROOT: AtomicUsize = AtomicUsize::new(0);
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
    println!("{info}");
    std::io::stdout().flush()?;
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        let mut words = line.split_whitespace();
        let response = match words.next().unwrap_or("") {
            "exit" => break,
            "info" => info.clone(),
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
