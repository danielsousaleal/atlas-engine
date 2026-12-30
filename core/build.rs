use std::env;
use std::path::PathBuf;

fn main() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let root = manifest.parent().unwrap();
    let lib_dir = env::var("ATLAS_LIB_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| root.join("build").join("lib"));
    println!("cargo:rustc-link-search=native={}", lib_dir.display());
    println!("cargo:rustc-link-lib=static=atlas_alloc");
    println!("cargo:rustc-link-lib=static=atlas_opt");
    println!("cargo:rustc-link-lib=dylib=stdc++");
    println!("cargo:rustc-link-lib=dylib=m");
    println!("cargo:rerun-if-changed={}", lib_dir.join("libatlas_alloc.a").display());
    println!("cargo:rerun-if-changed={}", lib_dir.join("libatlas_opt.a").display());
    println!("cargo:rerun-if-env-changed=ATLAS_LIB_DIR");
}
