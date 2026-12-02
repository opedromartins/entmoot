fn main() {
    // ONNX Runtime's WebGPU provider is libwebgpu_dawn.so, which ort puts next
    // to the executable; without this the loader looks for it only in the
    // system's directories. (The desktop app's build.rs does the same.)
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        println!("cargo:rustc-link-arg-bins=-Wl,-rpath,$ORIGIN");
    }
}
