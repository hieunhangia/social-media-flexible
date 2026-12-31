use std::env;
use std::fs;
use std::path::Path;
use std::path::PathBuf;

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let dist_dir = manifest_dir.join("../../web/dist");
    let index_html = dist_dir.join("index.html");

    println!("cargo:rerun-if-changed={}", dist_dir.display());
    if dist_dir.is_dir() {
        emit_rerun_recursive(&dist_dir);
    }

    if !index_html.is_file() {
        panic!(
            "Missing built frontend at '{}'. Run `npm --prefix web ci && npm --prefix web run build` before building smf-server.",
            index_html.display()
        );
    }
}

fn emit_rerun_recursive(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        println!("cargo:rerun-if-changed={}", path.display());
        if path.is_dir() {
            emit_rerun_recursive(&path);
        }
    }
}
