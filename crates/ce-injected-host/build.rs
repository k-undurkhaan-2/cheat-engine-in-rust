fn main() {
    println!("cargo:rerun-if-changed=supervisor.c");
    if std::env::var("TARGET").is_ok_and(|s| s == "x86_64-pc-windows-msvc") {
        cc::Build::new()
            .file("supervisor.c")
            .warnings(true)
            .compile("cer_supervisor");
    }
}
