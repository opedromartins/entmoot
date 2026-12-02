fn main() {
    // libwebgpu_dawn.so (the GPU provider of ONNX Runtime) sits next to the
    // executable, in the .deb and in the AppImage; see tauri.linux.conf.json.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        println!("cargo:rustc-link-arg-bins=-Wl,-rpath,$ORIGIN");
    }
    tauri_build::build()
}
