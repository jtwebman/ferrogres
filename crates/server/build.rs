// PG_VERSION (reported as `server_version`) from upstream's meson.build.
use std::{fs, path::Path};

fn main() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../upstream/meson.build");
    println!("cargo:rerun-if-changed={}", src.display());
    let text = fs::read_to_string(&src)
        .expect("read upstream meson.build (is the submodule checked out?)");
    let version = text
        .lines()
        .find_map(|l| l.trim().strip_prefix("version: '")?.split('\'').next())
        .expect("version: line in upstream meson.build");
    println!("cargo:rustc-env=PG_VERSION={version}");
}
