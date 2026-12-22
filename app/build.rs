fn main() {
    // Windows: put the pixel-art icon in the executable, where Explorer and the windows find it.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        // Unoptimized Rune layout can exceed the default Windows main-thread stack.
        if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
            && std::env::var("PROFILE").as_deref() == Ok("debug")
        {
            println!("cargo:rustc-link-arg-bin=gyr=/STACK:16777216");
        }
        println!("cargo:rerun-if-changed=assets/icon.ico");
        embed_resource::compile("assets/talaria.rc", embed_resource::NONE).manifest_optional().unwrap();
    }
}
