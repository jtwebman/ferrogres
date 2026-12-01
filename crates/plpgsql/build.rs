// The PL/pgSQL condition names (plerrcodes.h) from upstream's errcodes.txt,
// as generate-plerrcodes.pl picks them: error codes with a condition name.
use std::{env, fs, path::Path};

fn main() {
    let src =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../upstream/src/backend/utils/errcodes.txt");
    println!("cargo:rerun-if-changed={}", src.display());
    let text = fs::read_to_string(&src).expect("read upstream errcodes.txt");
    let mut out = String::from("&[\n");
    for line in text.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        if line.starts_with('#') || line.starts_with("Section:") || f.len() < 4 || f[1] != "E" {
            continue;
        }
        out += &format!("    (\"{}\", *b\"{}\"),\n", f[3], f[0]);
    }
    out += "]\n";
    fs::write(
        Path::new(&env::var("OUT_DIR").unwrap()).join("plerrcodes.rs"),
        out,
    )
    .unwrap();
}
