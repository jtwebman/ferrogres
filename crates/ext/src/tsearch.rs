//! Text search dictionary templates ([`Function::TsInit`](crate::Function::TsInit)).

use crate::{Result, host};

/// `TSL_FILTER`: the lexeme replaces the word for the next dictionaries.
pub const TSL_FILTER: u16 = 0x04;

/// `TSLexeme`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lexeme {
    pub nvariant: u16,
    pub flags: u16,
    pub lexeme: Vec<u8>,
}

impl Lexeme {
    pub fn new(lexeme: Vec<u8>) -> Lexeme {
        Lexeme {
            nvariant: 0,
            flags: 0,
            lexeme,
        }
    }
}

/// A dictionary option's value as written.
#[derive(Clone, Debug, PartialEq)]
pub enum DefArg {
    Str(String),
    Int(i32),
    /// The literal text of a float.
    Float(String),
    Bool(bool),
}

/// A dictionary option (`DefElem`).
#[derive(Clone, Debug, PartialEq)]
pub struct DefElem {
    pub name: String,
    pub arg: Option<DefArg>,
}

impl DefElem {
    /// `defGetString`.
    pub fn get_string(&self) -> Result<String> {
        host::result(host::def_elem(self).get_string())
    }
    /// `defGetBoolean`.
    pub fn get_bool(&self) -> Result<bool> {
        host::result(host::def_elem(self).get_bool())
    }
}

/// Where a dictionary's files are.
pub struct DictEnv<'a>(pub(crate) &'a types::tsearch::dict::DictEnv<'a>);

impl DictEnv<'_> {
    /// The lines (newline kept, checked as UTF-8) of `basename.ext` in
    /// `$SHAREDIR/tsearch_data` (`get_tsearch_config_filename` +
    /// `tsearch_readline`); `what` names the file in errors ("rules").
    pub fn read_file(&self, basename: &str, ext: &str, what: &'static str) -> Result<Vec<Vec<u8>>> {
        host::result(self.0.read_file(basename, ext, what))
    }
}

/// An initialized dictionary: its lexize.
pub trait TemplateDict: Send + Sync {
    /// The lexemes of `word`; `None` when the dictionary does not know it.
    fn lexize(&self, word: &[u8]) -> Result<Option<Vec<Lexeme>>>;
}

/// A template's init function (`dxsyn_init`, ...): the dictionary's
/// options to its initialized state.
pub type TemplateInit = fn(&[DefElem], &DictEnv) -> Result<Box<dyn TemplateDict>>;
