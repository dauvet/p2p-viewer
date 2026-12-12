fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").unwrap() != "windows" {
        return;
    }
    println!("cargo:rerun-if-changed=../win-hwenc");
    cc::Build::new()
        .cpp(true)
        .flag("/std:c++20")
        .flag("/EHsc")
        .include("../win-hwenc/include")
        .include("../win-hwenc/vendor/amf")
        .file("../win-hwenc/src/hwenc.cpp")
        .compile("win_hwenc");
    for lib in ["d3d11", "dxgi"] {
        println!("cargo:rustc-link-lib={lib}");
    }
}
