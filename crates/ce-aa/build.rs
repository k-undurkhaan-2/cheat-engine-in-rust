fn main() {
    println!("cargo:rerun-if-changed=native");
    println!("cargo:rerun-if-changed=../../vendor/asmtk/src");
    println!("cargo:rerun-if-changed=../../vendor/asmjit/asmjit");
    let target = std::env::var("TARGET").unwrap();
    assert!(
        target.ends_with("pc-windows-msvc"),
        "AA requires the MSVC toolchain"
    );
    let static_crt = std::env::var("CARGO_CFG_TARGET_FEATURE")
        .unwrap_or_default()
        .contains("crt-static");
    let dst = cmake::Config::new("native")
        .define(
            "CMAKE_MSVC_RUNTIME_LIBRARY",
            if static_crt {
                "MultiThreaded"
            } else {
                "MultiThreadedDLL"
            },
        )
        .build();
    println!("cargo:rustc-link-search=native={}/lib", dst.display());
    println!("cargo:rustc-link-lib=static=cer_assembler");
}
