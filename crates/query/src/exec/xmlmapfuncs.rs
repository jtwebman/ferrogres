//! The SQL to XML mapping functions (table_to_xml, query_to_xml, ...), the
//! SPI side of src/backend/utils/adt/xml.c; the text building is in
//! `xml::xmlmap`. Only built with the `xml` feature.

use super::funcs::{FnCx, Native};
use super::typeio::{self, IoCx};
use super::xmlfuncs::map_sql_value_to_xml_value;
use crate::spi::{Spi, SpiColumn, SpiKind, SpiResult};
use errors::{Result, error, sqlstate};
use parser::RawParseMode;
use parser::ast::FetchDirection;
use storage::Oid;
use types::Datum;
use xml::xmlmap::{self as m, TypeCatalog};

const REGCLASS: Oid = 2205;

struct Cat<'a, 'b>(&'a IoCx<'b>);

impl TypeCatalog for Cat<'_, '_> {
    fn dbname(&self) -> String {
        dbname(self.0)
    }
    fn type_info(&self, typ: u32) -> (bool, String, String) {
        let cat = self.0.cat;
        cat.typ(typ).map_or_else(Default::default, |t| {
            let nsp = cat.namespace(t.typnamespace).map(|n| n.nspname.clone());
            (
                t.typtype == b'd',
                nsp.unwrap_or_default(),
                t.typname.clone(),
            )
        })
    }
    fn base_type_and_typmod(&self, typ: u32) -> (u32, i32) {
        self.0.cat.base_type_and_typmod(typ, -1)
    }
    fn xmlbinary_hex(&self) -> bool {
        self.0.dt.xmlbinary_hex
    }
}

fn dbname(io: &IoCx) -> String {
    let cat = io.cat;
    cat.database(cat.db.oid)
        .map_or_else(String::new, |d| d.datname.clone())
}

fn nspname(io: &IoCx, nspid: Oid) -> Result<String> {
    io.cat
        .namespace(nspid)
        .map(|n| n.nspname.clone())
        .ok_or_else(|| {
            error!(
                sqlstate::UNDEFINED_SCHEMA,
                "schema with OID %u does not exist", nspid
            )
        })
}

fn relname(io: &IoCx, relid: Oid) -> String {
    io.cat
        .rel(relid)
        .map_or_else(String::new, |r| r.relname.clone())
}

fn spi<'a>(io: &IoCx<'a>) -> Result<Spi<'a>> {
    Spi::from_io(io).ok_or_else(|| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "function needs a session but has none"
        )
    })
}

fn run(spi: &Spi, sql: &str) -> Result<SpiResult> {
    let ctx = |e| crate::spi::sql_statement_context(e, sql);
    let plan = spi.prepare(sql, RawParseMode::Default, None).map_err(ctx)?;
    spi.execute(&plan, &[], 0).map_err(ctx)
}

/// xml.c query_to_oid_list
fn oid_list(spi: &Spi, sql: &str) -> Result<Vec<Oid>> {
    let r = run(spi, sql)?;
    Ok(r.rows
        .iter()
        .filter_map(|row| row[0].as_ref().map(Datum::as_oid))
        .collect())
}

fn schema_visible_tables(spi: &Spi, nspid: Oid) -> Result<Vec<Oid>> {
    oid_list(
        spi,
        &format!(
            "SELECT oid FROM pg_catalog.pg_class WHERE relnamespace = {nspid} AND relkind IN ('r','m','v') AND pg_catalog.has_table_privilege (oid, 'SELECT') ORDER BY relname;"
        ),
    )
}

const VISIBLE_SCHEMAS: &str = "SELECT oid FROM pg_catalog.pg_namespace WHERE pg_catalog.has_schema_privilege (oid, 'USAGE') AND NOT (nspname ~ '^pg_' OR nspname = 'information_schema')";

fn database_visible_schemas(spi: &Spi) -> Result<Vec<Oid>> {
    oid_list(spi, &format!("{VISIBLE_SCHEMAS} ORDER BY nspname;"))
}

fn database_visible_tables(spi: &Spi) -> Result<Vec<Oid>> {
    oid_list(
        spi,
        &format!(
            "SELECT oid FROM pg_catalog.pg_class WHERE relkind IN ('r','m','v') AND pg_catalog.has_table_privilege(pg_class.oid, 'SELECT') AND relnamespace IN ({VISIBLE_SCHEMAS});"
        ),
    )
}

/// The mapped rows of a result, appended to `result`.
fn rows_to_xml(
    io: &IoCx,
    result: &mut String,
    cols: &[SpiColumn],
    rows: &[super::expr::Row],
    tablename: Option<&str>,
    o: &Opts,
    top_level: bool,
) -> Result<()> {
    for row in rows {
        let mut vals = Vec::with_capacity(cols.len());
        for (c, v) in cols.iter().zip(row) {
            vals.push((
                c.name.as_str(),
                v.as_ref()
                    .map(|d| map_sql_value_to_xml_value(io, d, c.typ, true))
                    .transpose()?,
            ));
        }
        m::row_to_xmlelement(
            result,
            tablename,
            &vals,
            o.nulls,
            o.tableforest,
            &o.targetns,
            top_level,
        );
    }
    Ok(())
}

struct Opts {
    nulls: bool,
    tableforest: bool,
    targetns: String,
}

fn opts(a: &[Option<Datum>]) -> Opts {
    // (nulls, tableforest, targetns): the last three arguments
    let n = a.len();
    Opts {
        nulls: a[n - 3].as_ref().unwrap().as_bool(),
        tableforest: a[n - 2].as_ref().unwrap().as_bool(),
        targetns: text(&a[n - 1]),
    }
}

fn text(d: &Option<Datum>) -> String {
    String::from_utf8_lossy(d.as_ref().unwrap().as_bytes()).into_owned()
}

fn name_arg(d: &Option<Datum>) -> String {
    let b = d.as_ref().unwrap().as_bytes();
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..end]).into_owned()
}

fn out(s: String) -> Result<Option<Datum>> {
    Ok(Some(Datum::from_bytes(s.into_bytes())))
}

/// xml.c query_to_xml_internal
fn query_to_xml_internal(
    io: &IoCx,
    spi: &Spi,
    query: &str,
    tablename: Option<&str>,
    xmlschema: Option<&str>,
    o: &Opts,
    top_level: bool,
) -> Result<String> {
    let xmltn = tablename.map_or_else(
        || "table".to_string(),
        |t| xml::map_sql_identifier_to_xml_name(t, true, false),
    );
    let r = run(spi, query)?;
    if r.kind != SpiKind::Select {
        return Err(error!(sqlstate::DATA_EXCEPTION, "invalid query"));
    }
    let mut res = String::new();
    if !o.tableforest {
        m::root_element_start(&mut res, &xmltn, xmlschema, &o.targetns, top_level);
        res.push('\n');
    }
    if let Some(s) = xmlschema {
        res.push_str(s);
        res.push_str("\n\n");
    }
    rows_to_xml(io, &mut res, &r.columns, &r.rows, tablename, o, top_level)?;
    if !o.tableforest {
        m::root_element_end(&mut res, &xmltn);
    }
    Ok(res)
}

/// xml.c table_to_xml_internal
fn table_to_xml_internal(
    io: &IoCx,
    spi: &Spi,
    relid: Oid,
    xmlschema: Option<&str>,
    o: &Opts,
    top_level: bool,
) -> Result<String> {
    let rel = typeio::output(io, REGCLASS, &Datum::from_oid(relid))?;
    query_to_xml_internal(
        io,
        spi,
        &format!("SELECT * FROM {rel}"),
        Some(&relname(io, relid)),
        xmlschema,
        o,
        top_level,
    )
}

/// The live columns of a relation (name, type).
fn live_columns(io: &IoCx, relid: Oid) -> Vec<(String, u32)> {
    io.cat
        .columns(relid)
        .iter()
        .filter(|a| !a.attisdropped)
        .map(|a| (a.attname.clone(), a.atttypid))
        .collect()
}

/// xml.c map_sql_table_to_xmlschema for a relation.
fn rel_xmlschema(io: &IoCx, relid: Oid, o: &Opts) -> Result<String> {
    let nsp = nspname(io, io.cat.rel(relid).map_or(0, |r| r.relnamespace))?;
    Ok(m::table_to_xmlschema(
        &Cat(io),
        &live_columns(io, relid),
        Some((&nsp, &relname(io, relid))),
        o.nulls,
        o.tableforest,
        &o.targetns,
    ))
}

fn cols_xmlschema(io: &IoCx, cols: &[SpiColumn], o: &Opts) -> String {
    let atts: Vec<_> = cols.iter().map(|c| (c.name.clone(), c.typ)).collect();
    m::table_to_xmlschema(&Cat(io), &atts, None, o.nulls, o.tableforest, &o.targetns)
}

/// The columns of `query` (SPI_prepare + SPI_cursor_open).
fn query_columns(spi: &Spi, query: &str) -> Result<Vec<SpiColumn>> {
    let ctx = |e| crate::spi::sql_statement_context(e, query);
    let plan = spi
        .prepare(query, RawParseMode::Default, None)
        .map_err(ctx)?;
    Spi::check_cursor_plan(&plan)?;
    Ok(plan.columns().unwrap_or_default().to_vec())
}

fn table_to_xml(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let relid = a[0].as_ref().unwrap().as_oid();
    let spi = spi(cx.io)?;
    out(table_to_xml_internal(
        cx.io,
        &spi,
        relid,
        None,
        &opts(a),
        true,
    )?)
}

fn query_to_xml(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let spi = spi(cx.io)?;
    out(query_to_xml_internal(
        cx.io,
        &spi,
        &text(&a[0]),
        None,
        None,
        &opts(a),
        true,
    )?)
}

fn cursor_to_xml(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let name = text(&a[0]);
    let count = a[1].as_ref().unwrap().as_i32();
    let o = opts(a);
    let spi = spi(cx.io)?;
    let mut res = String::new();
    if !o.tableforest {
        m::root_element_start(&mut res, "table", None, &o.targetns, true);
        res.push('\n');
    }
    let (cols, rows, _) = spi.cursor_fetch(&name, FetchDirection::Forward, count as i64, false)?;
    rows_to_xml(cx.io, &mut res, &cols, &rows, None, &o, true)?;
    if !o.tableforest {
        m::root_element_end(&mut res, "table");
    }
    out(res)
}

fn table_to_xmlschema(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    out(rel_xmlschema(
        cx.io,
        a[0].as_ref().unwrap().as_oid(),
        &opts(a),
    )?)
}

fn query_to_xmlschema(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let spi = spi(cx.io)?;
    let cols = query_columns(&spi, &text(&a[0]))?;
    out(cols_xmlschema(cx.io, &cols, &opts(a)))
}

fn cursor_to_xmlschema(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let name = text(&a[0]);
    let spi = spi(cx.io)?;
    let (cols, _, _) = spi.cursor_fetch(&name, FetchDirection::Forward, 0, true)?;
    if cols.is_empty() {
        return Err(error!(
            sqlstate::INVALID_CURSOR_STATE,
            "portal \"%s\" does not return tuples", name
        ));
    }
    out(cols_xmlschema(cx.io, &cols, &opts(a)))
}

fn table_to_xml_and_xmlschema(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let relid = a[0].as_ref().unwrap().as_oid();
    let o = opts(a);
    let schema = rel_xmlschema(cx.io, relid, &o)?;
    let spi = spi(cx.io)?;
    out(table_to_xml_internal(
        cx.io,
        &spi,
        relid,
        Some(&schema),
        &o,
        true,
    )?)
}

fn query_to_xml_and_xmlschema(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let query = text(&a[0]);
    let o = opts(a);
    let spi = spi(cx.io)?;
    let schema = cols_xmlschema(cx.io, &query_columns(&spi, &query)?, &o);
    out(query_to_xml_internal(
        cx.io,
        &spi,
        &query,
        None,
        Some(&schema),
        &o,
        true,
    )?)
}

/// xml.c schema_to_xml_internal
fn schema_to_xml_internal(
    io: &IoCx,
    spi: &Spi,
    nspid: Oid,
    xmlschema: Option<&str>,
    o: &Opts,
    top_level: bool,
) -> Result<String> {
    let xmlsn = xml::map_sql_identifier_to_xml_name(&nspname(io, nspid)?, true, false);
    let mut res = String::new();
    m::root_element_start(&mut res, &xmlsn, xmlschema, &o.targetns, top_level);
    res.push('\n');
    if let Some(s) = xmlschema {
        res.push_str(s);
        res.push_str("\n\n");
    }
    for relid in schema_visible_tables(spi, nspid)? {
        res.push_str(&table_to_xml_internal(io, spi, relid, None, o, false)?);
        res.push('\n');
    }
    m::root_element_end(&mut res, &xmlsn);
    Ok(res)
}

fn lookup_schema(io: &IoCx, name: &str) -> Result<Oid> {
    Ok(io
        .cat
        .lookup_explicit_namespace(io.sp, name, false)?
        .unwrap_or(0))
}

fn schema_to_xml(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let nspid = lookup_schema(cx.io, &name_arg(&a[0]))?;
    let spi = spi(cx.io)?;
    out(schema_to_xml_internal(
        cx.io,
        &spi,
        nspid,
        None,
        &opts(a),
        true,
    )?)
}

/// xml.c schema_to_xmlschema_internal
fn schema_to_xmlschema_internal(
    io: &IoCx,
    spi: &Spi,
    schemaname: &str,
    o: &Opts,
) -> Result<String> {
    let nspid = lookup_schema(io, schemaname)?;
    let mut res = String::new();
    m::xsd_schema_element_start(&mut res, &o.targetns);
    let rels = schema_visible_tables(spi, nspid)?;
    let tupdescs: Vec<Vec<u32>> = rels
        .iter()
        .map(|&r| live_columns(io, r).into_iter().map(|c| c.1).collect())
        .collect();
    res.push_str(&m::typecoll_to_xmlschema_types(&Cat(io), &tupdescs));
    let names: Vec<String> = rels.iter().map(|&r| relname(io, r)).collect();
    res.push_str(&m::schema_to_xmlschema_types(
        &dbname(io),
        &nspname(io, nspid)?,
        &names,
        o.tableforest,
    ));
    m::xsd_schema_element_end(&mut res);
    Ok(res)
}

fn schema_to_xmlschema(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let spi = spi(cx.io)?;
    out(schema_to_xmlschema_internal(
        cx.io,
        &spi,
        &name_arg(&a[0]),
        &opts(a),
    )?)
}

fn schema_to_xml_and_xmlschema(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let name = name_arg(&a[0]);
    let o = opts(a);
    let nspid = lookup_schema(cx.io, &name)?;
    let spi = spi(cx.io)?;
    let schema = schema_to_xmlschema_internal(cx.io, &spi, &name, &o)?;
    out(schema_to_xml_internal(
        cx.io,
        &spi,
        nspid,
        Some(&schema),
        &o,
        true,
    )?)
}

/// xml.c database_to_xml_internal
fn database_to_xml_internal(
    io: &IoCx,
    spi: &Spi,
    xmlschema: Option<&str>,
    o: &Opts,
) -> Result<String> {
    let xmlcn = xml::map_sql_identifier_to_xml_name(&dbname(io), true, false);
    let mut res = String::new();
    m::root_element_start(&mut res, &xmlcn, xmlschema, &o.targetns, true);
    res.push('\n');
    if let Some(s) = xmlschema {
        res.push_str(s);
        res.push_str("\n\n");
    }
    for nspid in database_visible_schemas(spi)? {
        res.push_str(&schema_to_xml_internal(io, spi, nspid, None, o, false)?);
        res.push('\n');
    }
    m::root_element_end(&mut res, &xmlcn);
    Ok(res)
}

fn database_to_xml(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let spi = spi(cx.io)?;
    out(database_to_xml_internal(cx.io, &spi, None, &opts(a))?)
}

/// xml.c database_to_xmlschema_internal
fn database_to_xmlschema_internal(io: &IoCx, spi: &Spi, o: &Opts) -> Result<String> {
    let mut res = String::new();
    m::xsd_schema_element_start(&mut res, &o.targetns);
    let rels = database_visible_tables(spi)?;
    let nsps = database_visible_schemas(spi)?;
    let tupdescs: Vec<Vec<u32>> = rels
        .iter()
        .map(|&r| live_columns(io, r).into_iter().map(|c| c.1).collect())
        .collect();
    res.push_str(&m::typecoll_to_xmlschema_types(&Cat(io), &tupdescs));
    // a schema dropped concurrently is skipped
    let names: Vec<String> = nsps
        .iter()
        .filter_map(|&n| io.cat.namespace(n).map(|n| n.nspname.clone()))
        .collect();
    res.push_str(&m::catalog_to_xmlschema_types(&dbname(io), &names));
    m::xsd_schema_element_end(&mut res);
    Ok(res)
}

fn database_to_xmlschema(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let spi = spi(cx.io)?;
    out(database_to_xmlschema_internal(cx.io, &spi, &opts(a))?)
}

fn database_to_xml_and_xmlschema(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let o = opts(a);
    let spi = spi(cx.io)?;
    let schema = database_to_xmlschema_internal(cx.io, &spi, &o)?;
    out(database_to_xml_internal(cx.io, &spi, Some(&schema), &o)?)
}

pub fn native(prosrc: &str) -> Option<Native> {
    Some(Native::Scalar(match prosrc {
        "table_to_xml" => table_to_xml,
        "query_to_xml" => query_to_xml,
        "cursor_to_xml" => cursor_to_xml,
        "table_to_xmlschema" => table_to_xmlschema,
        "query_to_xmlschema" => query_to_xmlschema,
        "cursor_to_xmlschema" => cursor_to_xmlschema,
        "table_to_xml_and_xmlschema" => table_to_xml_and_xmlschema,
        "query_to_xml_and_xmlschema" => query_to_xml_and_xmlschema,
        "schema_to_xml" => schema_to_xml,
        "schema_to_xmlschema" => schema_to_xmlschema,
        "schema_to_xml_and_xmlschema" => schema_to_xml_and_xmlschema,
        "database_to_xml" => database_to_xml,
        "database_to_xmlschema" => database_to_xmlschema,
        "database_to_xml_and_xmlschema" => database_to_xml_and_xmlschema,
        _ => return None,
    }))
}
