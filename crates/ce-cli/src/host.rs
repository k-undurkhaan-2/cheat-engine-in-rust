fn main() {
    ce_core::windows::suppress_fault_dialogs();
    if std::env::args().nth(1).as_deref() == Some("--service") {
        let args: Vec<String> = std::env::args().collect();
        let result = (|| -> ce_core::Result<()> {
            if args.len() != 5 {
                return Err(ce_core::invalid(
                    "service requires pipe, token and controller PID",
                ));
            }
            ce_native::service_main(
                &args[2],
                &args[3],
                args[4]
                    .parse()
                    .map_err(|_| ce_core::invalid("invalid controller PID"))?,
                false,
            )
        })();
        if let Err(e) = result {
            eprintln!("{e}");
            std::process::exit(1);
        }
        return;
    }
    let result = std::env::args_os()
        .nth(1)
        .ok_or_else(|| ce_core::invalid("script host requires a report path"))
        .and_then(|path| ce_native::host_main(std::path::Path::new(&path)));
    if let Err(error) = result {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
