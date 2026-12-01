//! Explicitly invoked laboratory prototype; never part of `cer dll` execution.
#[cfg(all(windows, target_arch = "x86_64"))]
#[path = "inject_probe/prototype.rs"]
mod prototype;

fn main() {
    #[cfg(all(windows, target_arch = "x86_64"))]
    if let Err(error) = prototype::run() {
        eprintln!("{}", serde_json::json!({"error":error.to_string()}));
        std::process::exit(1);
    }
    #[cfg(not(all(windows, target_arch = "x86_64")))]
    {
        eprintln!("injection prototype requires Windows x64");
        std::process::exit(1);
    }
}
