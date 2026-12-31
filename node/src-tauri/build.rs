fn main() {
    #[cfg(target_os = "macos")]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rerun-if-changed=src/sparkle.m");
        cc::Build::new()
            .file("src/sparkle.m")
            .flag("-fobjc-arc")
            .compile("node_sparkle");
        println!("cargo:rerun-if-changed=src/moving_pictures.m");
        cc::Build::new()
            .file("src/moving_pictures.m")
            .flag("-fobjc-arc")
            .compile("node_moving_pictures");
        for framework in [
            "AVFoundation",
            "CoreGraphics",
            "CoreImage",
            "CoreMedia",
            "CoreVideo",
            "Foundation",
            "ImageIO",
            "Vision",
        ] {
            println!("cargo:rustc-link-lib=framework={framework}");
        }
    }
    tauri_build::build()
}
