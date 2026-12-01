//! XML and SQL/JSON syntax: XMLTABLE, XML functions, JSON constructors,
//! JSON query functions, JSON_TABLE, IS JSON.

use super::*;

impl Parser<'_, '_> {
    /// xmltable (not parsed yet).
    pub(crate) fn xmltable(&mut self) -> Result<RangeTableFunc> {
        self.skip()?;
        self.syntax_error()
    }

    /// json_table (not parsed yet).
    pub(crate) fn json_table(&mut self) -> Result<JsonTable> {
        self.skip()?;
        self.syntax_error()
    }

    /// json_aggregate_func (not parsed yet).
    pub(crate) fn json_aggregate_func(&mut self) -> Result<Node> {
        self.skip()?;
        self.syntax_error()
    }
}
