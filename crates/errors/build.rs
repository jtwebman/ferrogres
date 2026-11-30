// Generates SqlState constants from upstream's errcodes.txt.
use std::{env, fs, path::Path};

fn main() {
    let src =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../upstream/src/backend/utils/errcodes.txt");
    println!("cargo:rerun-if-changed={}", src.display());
    let text = fs::read_to_string(&src)
        .expect("read upstream errcodes.txt (is the submodule checked out?)");
    let mut out = String::new();
    for line in text.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        if line.starts_with('#') || line.starts_with("Section:") || f.len() < 3 {
            continue;
        }
        // f = [code, kind, ERRCODE_MACRO, optional spec_name]
        let name = f[2].trim_start_matches("ERRCODE_");
        out += &format!("pub const {name}: SqlState = SqlState(*b\"{}\");\n", f[0]);
    }
    fs::write(
        Path::new(&env::var("OUT_DIR").unwrap()).join("sqlstate.rs"),
        out,
    )
    .unwrap();
}
