// Generates the keyword table from upstream's kwlist.h.
use std::{env, fs, path::Path};

fn main() {
    let src =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../upstream/src/include/parser/kwlist.h");
    println!("cargo:rerun-if-changed={}", src.display());
    let text =
        fs::read_to_string(&src).expect("read upstream kwlist.h (is the submodule checked out?)");
    let mut variants = String::new();
    let mut table = String::new();
    let mut prev = String::new();
    let mut max_len = 0;
    let mut n = 0;
    for line in text.lines() {
        // PG_KEYWORD("abort", ABORT_P, UNRESERVED_KEYWORD, BARE_LABEL)
        let Some(rest) = line.strip_prefix("PG_KEYWORD(\"") else {
            continue;
        };
        let (name, rest) = rest.split_once('"').unwrap();
        let rest = rest.split(')').next().unwrap();
        let f: Vec<&str> = rest.split(',').map(str::trim).collect();
        let (token, category, label) = (f[1], f[2], f[3]);
        assert!(name > prev.as_str(), "kwlist.h not sorted at {name}");
        let category = match category {
            "UNRESERVED_KEYWORD" => "Unreserved",
            "COL_NAME_KEYWORD" => "ColName",
            "TYPE_FUNC_NAME_KEYWORD" => "TypeFuncName",
            "RESERVED_KEYWORD" => "Reserved",
            c => panic!("unknown keyword category {c}"),
        };
        let bare = match label {
            "BARE_LABEL" => true,
            "AS_LABEL" => false,
            l => panic!("unknown label kind {l}"),
        };
        variants += &format!("    {token},\n");
        table +=
            &format!("    (\"{name}\", Keyword::{token}, KeywordCategory::{category}, {bare}),\n");
        max_len = max_len.max(name.len());
        prev = name.to_owned();
        n += 1;
    }
    let out = format!(
        "/// A keyword token, named like gram.y's token (`SELECT`, `ADD_P`, ...).\n\
         /// Declared in kwlist.h order, so `kw as usize` indexes `KEYWORDS`.\n\
         #[allow(non_camel_case_types)]\n\
         #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]\n\
         pub enum Keyword {{\n{variants}}}\n\n\
         const MAX_KEYWORD_LEN: usize = {max_len};\n\n\
         /// (text, keyword, category, bare label), sorted by text.\n\
         static KEYWORDS: [(&str, Keyword, KeywordCategory, bool); {n}] = [\n{table}];\n"
    );
    fs::write(
        Path::new(&env::var("OUT_DIR").unwrap()).join("keywords.rs"),
        out,
    )
    .unwrap();
}
