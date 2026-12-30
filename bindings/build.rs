use std::path::PathBuf;

fn main() {
    let here = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let root = here.parent().unwrap().to_path_buf();
    let alloc_dir = root.join("allocator/build");
    let opt_dir = root.join("optimizer/build");
    println!("cargo:rustc-link-search=native={}", alloc_dir.display());
    println!("cargo:rustc-link-search=native={}", opt_dir.display());
    println!("cargo:rustc-link-lib=static=atlas_alloc");
    println!("cargo:rustc-link-lib=static=atlas_opt");
    println!("cargo:rustc-link-lib=stdc++");
    println!("cargo:rerun-if-changed={}", alloc_dir.join("libatlas_alloc.a").display());
    println!("cargo:rerun-if-changed={}", opt_dir.join("libatlas_opt.a").display());
    println!("cargo:rerun-if-changed={}", here.join("src/lib.rs").display());
}
