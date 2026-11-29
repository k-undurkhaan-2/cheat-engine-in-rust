fn main() {
    let result = std::env::args_os()
        .nth(1)
        .ok_or_else(|| ce_core::invalid("script host requires a report path"))
        .and_then(|path| ce_native::host_main(std::path::Path::new(&path)));
    if let Err(error) = result {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
