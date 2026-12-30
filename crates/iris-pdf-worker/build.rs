fn main() {
    println!("cargo:rerun-if-changed=Info.plist");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
        let plist = format!("{manifest_dir}/Info.plist");
        println!(
            "cargo:rustc-link-arg-bin=iris-pdf-worker=-Wl,-sectcreate,__TEXT,__info_plist,{plist}"
        );
    }
}
