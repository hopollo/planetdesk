fn main() {
    println!("cargo:rerun-if-changed=assets/planetdesk.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/planetdesk.ico")
            .set("ProductName", "PlanetDesk")
            .set("FileDescription", "PlanetDesk");
        res.compile().expect("embed Windows icon resource");
    }
}
