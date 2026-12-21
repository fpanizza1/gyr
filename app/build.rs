fn main() {
    // Windows: put the pixel-art icon in the executable, where Explorer and the windows find it.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rerun-if-changed=assets/icon.ico");
        embed_resource::compile("assets/talaria.rc", embed_resource::NONE).manifest_optional().unwrap();
    }
}
