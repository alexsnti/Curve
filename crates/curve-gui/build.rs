//! Embeds the application icon in the Windows executable.

fn main() {
    println!("cargo:rerun-if-changed=../../assets/icon/curve.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../../assets/icon/curve.ico");
        if let Err(e) = res.compile() {
            // a missing resource compiler must not break the build: the app only loses its file icon
            println!("cargo:warning=icon not embedded: {e}");
        }
    }
}
