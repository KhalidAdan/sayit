//! Give the Windows exe its icon and the details Explorer and Task Manager
//! show. Everywhere else this does nothing.

fn main() {
    println!("cargo:rerun-if-changed=icons/icon.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    winresource::WindowsResource::new()
        .set_icon("icons/icon.ico")
        .set("ProductName", "sayit")
        .set("FileDescription", "sayit")
        .compile()
        .expect("cannot embed the Windows resources");
}
