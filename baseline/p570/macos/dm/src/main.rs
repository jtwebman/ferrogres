use std::io::{BufRead, Write};
fn main() {
    let stdin = std::io::stdin();
    let mut out = std::io::BufWriter::new(std::io::stdout());
    for line in stdin.lock().lines() {
        let line = line.unwrap();
        let mut res = String::new();
        let mut rest = line.as_str();
        while let Some(i) = rest.find("_R") {
            res.push_str(&rest[..i]);
            let tail = &rest[i..];
            let end = tail.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '$')).unwrap_or(tail.len());
            let sym = &tail[..end];
            match rustc_demangle::try_demangle(sym) {
                Ok(d) => res.push_str(&format!("{:#}", d)),
                Err(_) => res.push_str(sym),
            }
            rest = &tail[end..];
        }
        res.push_str(rest);
        writeln!(out, "{}", res).unwrap();
    }
}
