//! The one place plpgsql's values (`ext::Datum`) meet the server's
//! (`types::Datum`): where it still calls query/catalog internals that take
//! server datums. P8-11h removes those calls and this file.

use ext::Datum;

pub type Row = Vec<Option<Datum>>;
/// A row of server datums (query internals take these).
pub type HostRow = Vec<Option<types::Datum>>;

pub fn to_host(d: &Datum) -> types::Datum {
    ext::host::host_datum(d.clone())
}

pub fn from_host(d: &types::Datum) -> Datum {
    ext::host::datum(d)
}

pub fn to_host_opt(d: &Option<Datum>) -> Option<types::Datum> {
    d.as_ref().map(to_host)
}

pub fn from_host_opt(d: &Option<types::Datum>) -> Option<Datum> {
    d.as_ref().map(from_host)
}

pub fn to_host_row(r: &[Option<Datum>]) -> HostRow {
    r.iter().map(to_host_opt).collect()
}

pub fn from_host_row(r: &[Option<types::Datum>]) -> Row {
    r.iter().map(from_host_opt).collect()
}

/// `query::spi::SpiResult` with plpgsql's values.
pub struct Res {
    pub kind: query::spi::SpiKind,
    pub columns: Vec<query::spi::SpiColumn>,
    pub rows: Vec<Row>,
    pub processed: u64,
    pub error: Option<errors::PgError>,
}

pub fn res(r: query::spi::SpiResult) -> Res {
    Res {
        kind: r.kind,
        columns: r.columns,
        rows: r.rows.iter().map(|r| from_host_row(r)).collect(),
        processed: r.processed,
        error: r.error,
    }
}

/// A `text[]` of `items` (`catalog::make_array` takes server datums).
pub fn text_array(items: &[String]) -> Datum {
    let elems: Vec<types::Datum> = (items.iter())
        .map(|a| types::Datum::from_bytes(types::textin(a)))
        .collect();
    from_host(&catalog::make_array(25, 0, &elems, -1, b'i'))
}
