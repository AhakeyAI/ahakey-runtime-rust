fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rerun-if-changed=native/macos/Pairing.m");
        cc::Build::new()
            .file("native/macos/Pairing.m")
            .flag("-fobjc-arc")
            .compile("ahakey_pairing");
        for framework in ["Foundation", "IOBluetooth", "CoreBluetooth"] {
            println!("cargo:rustc-link-lib=framework={framework}");
        }
    }
}
