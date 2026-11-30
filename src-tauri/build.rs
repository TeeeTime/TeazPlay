use std::path::PathBuf;

fn main() {
    // Compile the vendored playfair (FairPlay v3) implementation. See vendor/README.md.
    let dir = std::path::Path::new("vendor/playfair");
    let mut build = cc::Build::new();
    for file in [
        "playfair.c",
        "omg_hax.c",
        "modified_md5.c",
        "sap_hash.c",
        "hand_garble.c",
    ] {
        build.file(dir.join(file));
    }
    build
        .include(dir)
        .warnings(false)
        .opt_level(2)
        .compile("playfair");
    println!("cargo:rerun-if-changed=vendor/playfair");

    link_ffmpeg();

    tauri_build::build();
}

/// Links the minimal static FFmpeg built by `scripts/build-ffmpeg.ps1` and compiles the
/// C bridge in `native/teaz_audio.c`.
fn link_ffmpeg() {
    println!("cargo:rerun-if-env-changed=FFMPEG_DIR");
    println!("cargo:rerun-if-changed=native/teaz_audio.c");
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let ffmpeg = std::env::var_os("FFMPEG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| manifest.join("third_party").join("ffmpeg"));
    println!(
        "cargo:rerun-if-changed={}",
        ffmpeg.join(".version").display()
    );

    let include = ffmpeg.join("include");
    let lib = ffmpeg.join("lib");
    if !include.join("libavcodec").join("avcodec.h").exists() {
        panic!(
            "\n\nFFmpeg not found in {}.\n\
             Build it once with:  powershell -ExecutionPolicy Bypass -File scripts\\build-ffmpeg.ps1\n\
             (or point FFMPEG_DIR at an existing build). See README.md.\n\n",
            ffmpeg.display()
        );
    }

    cc::Build::new()
        .file("native/teaz_audio.c")
        .include(&include)
        .opt_level(2)
        .compile("teaz_audio");

    println!("cargo:rustc-link-search=native={}", lib.display());
    for name in ["swresample", "avcodec", "avutil"] {
        println!("cargo:rustc-link-lib=static={name}");
    }
    // System libraries FFmpeg's Windows build depends on (from its pkg-config files).
    for name in ["user32", "bcrypt", "ole32"] {
        println!("cargo:rustc-link-lib=dylib={name}");
    }
}
