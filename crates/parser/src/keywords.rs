//! SQL keywords, generated at build time from `src/include/parser/kwlist.h`.

/// Keyword category (`src/include/common/keywords.h`). The grammar uses it to
/// decide where a keyword may also serve as an identifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum KeywordCategory {
    Unreserved,
    ColName,
    TypeFuncName,
    Reserved,
}

include!(concat!(env!("OUT_DIR"), "/keywords.rs"));

/// Every keyword in kwlist.h order: text, category, `BARE_LABEL`
/// (`ScanKeywords`, `ScanKeywordCategories`, `ScanKeywordBareLabel`).
pub fn all() -> impl Iterator<Item = (&'static str, KeywordCategory, bool)> {
    KEYWORDS.iter().map(|k| (k.0, k.2, k.3))
}

impl Keyword {
    /// The keyword's lower-case text, e.g. `"select"` (upstream's `yylval->keyword`).
    pub fn text(self) -> &'static str {
        KEYWORDS[self as usize].0
    }

    pub fn category(self) -> KeywordCategory {
        KEYWORDS[self as usize].2
    }

    /// True for `BARE_LABEL` keywords: usable as a column label without `AS`.
    pub fn bare_label(self) -> bool {
        KEYWORDS[self as usize].3
    }

    /// Case-insensitive lookup that folds only ASCII `A`-`Z`, like
    /// `src/common/kwlookup.c` ScanKeywordLookup.
    pub fn lookup(word: &str) -> Option<Keyword> {
        if word.len() > MAX_KEYWORD_LEN {
            return None;
        }
        let mut buf = [0u8; MAX_KEYWORD_LEN];
        let lower = &mut buf[..word.len()];
        lower.copy_from_slice(word.as_bytes());
        lower.make_ascii_lowercase();
        let &c @ b'a'..=b'z' = lower.first()? else {
            return None;
        };
        let (lo, hi) = BY_FIRST[(c - b'a') as usize];
        let ks = &KEYWORDS[lo as usize..hi as usize];
        ks.binary_search_by(|k| k.0.as_bytes().cmp(lower))
            .ok()
            .map(|i| ks[i].1)
    }
}

/// `KEYWORDS`' range of each first letter (the lookup searches one
/// letter's, P5-36c).
static BY_FIRST: [(u16, u16); 26] = {
    let mut t = [(0u16, 0u16); 26];
    let mut i = 0;
    while i < KEYWORDS.len() {
        let c = (KEYWORDS[i].0.as_bytes()[0] - b'a') as usize;
        if t[c].1 == 0 {
            t[c].0 = i as u16;
        }
        t[c].1 = i as u16 + 1;
        i += 1;
    }
    t
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table() {
        assert_eq!(KEYWORDS.len(), 499); // kwlist.h at the pinned upstream commit
        assert_eq!(Keyword::lookup("SeLeCt"), Some(Keyword::SELECT));
        assert_eq!(Keyword::lookup("add"), Some(Keyword::ADD_P));
        assert_eq!(Keyword::ADD_P.text(), "add");
        assert_eq!(Keyword::lookup("selectx"), None);
        assert_eq!(
            Keyword::lookup("a_very_long_word_that_is_not_a_keyword"),
            None
        );
        // Non-ASCII case folding must not apply (Turkish dotted I etc.).
        assert_eq!(Keyword::lookup("İn"), None);
        assert_eq!(Keyword::SELECT.category(), KeywordCategory::Reserved);
        assert_eq!(Keyword::BETWEEN.category(), KeywordCategory::ColName);
        assert_eq!(
            Keyword::AUTHORIZATION.category(),
            KeywordCategory::TypeFuncName
        );
        assert_eq!(Keyword::ABORT_P.category(), KeywordCategory::Unreserved);
        assert!(!Keyword::AS.bare_label());
        assert!(Keyword::ALL.bare_label());
        for (i, k) in KEYWORDS.iter().enumerate() {
            assert_eq!(Keyword::lookup(&k.0.to_uppercase()), Some(k.1));
            assert_eq!(k.1 as usize, i);
            assert_eq!(Keyword::lookup(k.0), Some(k.1));
        }
    }
}
