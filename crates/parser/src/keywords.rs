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
        let w = word.as_bytes();
        if w.len() > MAX_KEYWORD_LEN {
            return None;
        }
        // (an open-addressed table built at compile time, like
        // kwlookup.c's generated perfect hash: one or two probes)
        let mut i = kw_hash(w, true) as usize;
        loop {
            let slot = KW_TABLE[i & (KW_SLOTS - 1)];
            if slot == 0 {
                return None;
            }
            let k = &KEYWORDS[slot as usize - 1];
            if k.0.len() == w.len()
                && (w.iter().zip(k.0.as_bytes())).all(|(a, b)| a.to_ascii_lowercase() == *b)
            {
                return Some(k.1);
            }
            i += 1;
        }
    }
}

const KW_SLOTS: usize = 1024;

/// FNV-1a over the bytes, `fold`ing ASCII `A`-`Z`.
const fn kw_hash(w: &[u8], fold: bool) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    let mut i = 0;
    while i < w.len() {
        let b = if fold {
            w[i].to_ascii_lowercase()
        } else {
            w[i]
        };
        h = (h ^ b as u32).wrapping_mul(0x0100_0193);
        i += 1;
    }
    h
}

/// `KEYWORDS` index + 1 by [`kw_hash`] slot (0: empty), linear probing.
static KW_TABLE: [u16; KW_SLOTS] = {
    let mut t = [0u16; KW_SLOTS];
    let mut k = 0;
    while k < KEYWORDS.len() {
        let mut i = kw_hash(KEYWORDS[k].0.as_bytes(), false) as usize;
        while t[i & (KW_SLOTS - 1)] != 0 {
            i += 1;
        }
        t[i & (KW_SLOTS - 1)] = k as u16 + 1;
        k += 1;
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
