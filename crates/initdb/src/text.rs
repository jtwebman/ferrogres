//! Editing the sample config files and the BKI text (initdb.c replace_token,
//! replace_guc_value, escape_quotes*).

/// `escape_single_quotes_ascii`: `'` and `\` doubled.
pub fn escape_quotes(s: &str) -> String {
    s.replace('\'', "''").replace('\\', "\\\\")
}

/// `escape_quotes_bki`: escaped and wrapped in single quotes.
pub fn escape_quotes_bki(s: &str) -> String {
    format!("'{}'", escape_quotes(s))
}

/// `replace_token`: replace `token` where it is a whole word.
pub fn replace_token(lines: &mut [String], token: &str, replacement: &str) {
    for l in lines {
        let Some(at) = l.find(token) else { continue };
        let end = at + token.len();
        let before = at == 0 || l.as_bytes()[at - 1].is_ascii_whitespace();
        let after = end == l.len() || l.as_bytes()[end].is_ascii_whitespace();
        if before && after {
            l.replace_range(at..end, replacement);
        }
    }
}

/// `guc_value_requires_quotes`: plain identifiers and numbers with units
/// are written bare.
fn requires_quotes(v: &str) -> bool {
    let b = v.as_bytes();
    match b.first() {
        None => true,
        Some(c) if c.is_ascii_alphabetic() => !b.iter().all(u8::is_ascii_alphanumeric),
        Some(c) if c.is_ascii_digit() => {
            let rest = &b[b.iter().take_while(|c| c.is_ascii_digit()).count()..];
            !rest.iter().all(u8::is_ascii_alphabetic)
        }
        _ => true,
    }
}

/// `replace_guc_value`: make the possibly commented-out assignment of
/// `name` a live one with `value` (a comment if `comment`), keeping the
/// trailing comment's column; append one if the file has none.
pub fn replace_guc_value(lines: &mut Vec<String>, name: &str, value: &str, comment: bool) {
    let mut newline = String::new();
    if comment {
        newline.push('#');
    }
    newline += &format!("{name} = ");
    if requires_quotes(value) {
        newline += &format!("'{}'", escape_quotes(value));
    } else {
        newline += value;
    }
    for l in lines.iter_mut() {
        let t = l.trim_start_matches(|c: char| c == '#' || c.is_ascii_whitespace());
        if t.len() < name.len() || !t.is_char_boundary(name.len()) {
            continue;
        }
        if !t[..name.len()].eq_ignore_ascii_case(name) {
            continue;
        }
        let rest = t[name.len()..].trim_start_matches(|c: char| c.is_ascii_whitespace());
        if !rest.starts_with('=') {
            continue;
        }
        // the canonical casing shown in the file
        let skip = if comment { 1 } else { 0 };
        newline.replace_range(skip..skip + name.len(), &t[..name.len()]);
        match rest.rfind('#') {
            Some(p) => {
                let at = l.len() - rest.len() + p;
                let pad = at.max(newline.len() + 1) - newline.len();
                newline += &" ".repeat(pad);
                newline += &l[at..]; // includes the original newline
            }
            None => newline.push('\n'),
        }
        *l = newline;
        return;
    }
    newline.push('\n');
    lines.push(newline);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(s: &str) -> Vec<String> {
        s.split_inclusive('\n').map(String::from).collect()
    }

    #[test]
    fn token_whole_word_only() {
        let mut l = lines("host all all 127.0.0.1/32 @authmethodhost@\nx@authmethodhost@\n");
        replace_token(&mut l, "@authmethodhost@", "scram-sha-256");
        assert_eq!(l[0], "host all all 127.0.0.1/32 scram-sha-256\n");
        assert_eq!(l[1], "x@authmethodhost@\n");
    }

    #[test]
    fn guc_keeps_comment_column() {
        let mut l =
            lines("#max_connections = 100\t\t\t# (change requires restart)\n#port = 5432\n");
        replace_guc_value(&mut l, "max_connections", "50", false);
        assert_eq!(
            l[0],
            "max_connections = 50     # (change requires restart)\n"
        );
        replace_guc_value(&mut l, "port", "5432", true);
        assert_eq!(l[1], "#port = 5432\n");
        replace_guc_value(&mut l, "new_guc", "a b", false);
        assert_eq!(l[2], "new_guc = 'a b'\n");
        assert!(!requires_quotes("128MB") && requires_quotes("iso, mdy") && requires_quotes(""));
    }
}
