use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let prefix = match env::var_os("LIBGHOSTTY_VT_PREFIX") {
        Some(p) => PathBuf::from(p),
        None => manifest_dir.join("../.cache/libghostty-vt-out"),
    };
    let prefix = prefix.canonicalize().unwrap_or_else(|e| {
        panic!(
            "libghostty-vt prefix not found at {} ({e}). Run `bash e2e/scripts/build-libghostty-vt.sh` first.",
            prefix.display()
        )
    });

    let include_dir = prefix.join("include");
    let header = include_dir.join("ghostty/vt.h");
    let lib_src = prefix.join("lib/libghostty-vt.a");

    assert!(
        header.is_file(),
        "Missing header at {}. Run `bash e2e/scripts/build-libghostty-vt.sh`.",
        header.display()
    );
    assert!(
        lib_src.is_file(),
        "Missing static library at {}. Run `bash e2e/scripts/build-libghostty-vt.sh`.",
        lib_src.display()
    );

    println!("cargo:rerun-if-env-changed=LIBGHOSTTY_VT_PREFIX");
    println!("cargo:rerun-if-changed={}", header.display());
    println!("cargo:rerun-if-changed={}", lib_src.display());

    // Isolate the static archive in its own directory so macOS ld64 cannot prefer a sibling .dylib.
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let static_dir = out_dir.join("static-lib");
    fs::create_dir_all(&static_dir).expect("create static-lib dir");
    let lib_dst = static_dir.join("libghostty-vt.a");
    fs::copy(&lib_src, &lib_dst).expect("copy libghostty-vt.a");

    println!("cargo:rustc-link-search=native={}", static_dir.display());
    println!("cargo:rustc-link-lib=static=ghostty-vt");

    let bindings = bindgen::Builder::default()
        .header(header.to_string_lossy())
        .clang_arg(format!("-I{}", include_dir.display()))
        .clang_arg("-DGHOSTTY_STATIC")
        .parse_callbacks(Box::new(bindgen::CargoCallbacks::new()))
        .generate()
        .expect("generate bindgen bindings for ghostty/vt.h");

    bindings
        .write_to_file(out_dir.join("ghostty_vt_bindings.rs"))
        .expect("write ghostty_vt_bindings.rs");
}
