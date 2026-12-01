//! Debug aid: parse each argument (or each NUL-separated record of stdin) and
//! print one line per input: `OK`, or `ERROR\t<message>\t<position>`.
//! `VERBOSE=1` prints the trees instead; `TREE=1` prints `TREE\t<tree>` on one line.
use std::io::Read;

fn main() {
    let inputs: Vec<String> = if std::env::args().len() > 1 {
        std::env::args().skip(1).collect()
    } else {
        let mut s = String::new();
        std::io::stdin()
            .read_to_string(&mut s)
            .expect("utf-8 stdin");
        s.split('\0').map(str::to_owned).collect()
    };
    let verbose = std::env::var_os("VERBOSE").is_some();
    let tree = std::env::var_os("TREE").is_some();
    for sql in inputs {
        let mut notices = Vec::new();
        match parser::raw_parser(&sql, parser::LexerOptions::default(), &mut notices) {
            Ok(t) if verbose => println!("{t:#?}"),
            Ok(t) if tree => println!("TREE\t{t:?}"),
            Ok(_) => println!("OK"),
            Err(e) => println!(
                "ERROR\t{}\t{}",
                e.message.render().replace('\n', "\\n"),
                e.position.unwrap_or(0)
            ),
        }
    }
}
