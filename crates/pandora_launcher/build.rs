fn main() {
    // Windows gives the main thread only 1 MB of stack, which unoptimized UI code can overflow
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=/STACK:8388608");
    }

    windows();
}

#[cfg(windows)]
fn windows() {
    let mut res = winresource::WindowsResource::new();
    res.set_icon("../../package/windows.ico");
    res.compile().unwrap();
}

#[cfg(not(windows))]
fn windows() {}