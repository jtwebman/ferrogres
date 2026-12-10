//! SQL to XML mapping, the text-building half (xml.c "SQL to XML mapping
//! functions"). The query side (running queries, catalogs) is in the
//! `query` crate and hands over names, type OIDs and mapped values.

use crate::map_sql_identifier_to_xml_name as mapname;
use std::fmt::Write;

const NAMESPACE_XSI: &str = "http://www.w3.org/2001/XMLSchema-instance";
const NAMESPACE_XSD: &str = "http://www.w3.org/2001/XMLSchema";
const VARHDRSZ: i32 = 4;

const BOOL: u32 = 16;
const BYTEA: u32 = 17;
const INT8: u32 = 20;
const INT2: u32 = 21;
const INT4: u32 = 23;
const TEXT: u32 = 25;
const XML: u32 = 142;
const FLOAT4: u32 = 700;
const FLOAT8: u32 = 701;
const BPCHAR: u32 = 1042;
const VARCHAR: u32 = 1043;
const DATE: u32 = 1082;
const TIME: u32 = 1083;
const TIMESTAMP: u32 = 1114;
const TIMESTAMPTZ: u32 = 1184;
const TIMETZ: u32 = 1266;
const NUMERIC: u32 = 1700;

/// What the type mappings need from the catalogs.
pub trait TypeCatalog {
    fn dbname(&self) -> String;
    /// (is a domain, schema name, type name)
    fn type_info(&self, typ: u32) -> (bool, String, String);
    /// `getBaseTypeAndTypmod` with typmod -1.
    fn base_type_and_typmod(&self, typ: u32) -> (u32, i32);
    /// `xmlbinary = hex`
    fn xmlbinary_hex(&self) -> bool;
}

/// xml.c xmldata_root_element_start
pub fn root_element_start(
    result: &mut String,
    eltname: &str,
    xmlschema: Option<&str>,
    targetns: &str,
    top_level: bool,
) {
    let _ = write!(result, "<{eltname}");
    if top_level {
        let _ = write!(result, " xmlns:xsi=\"{NAMESPACE_XSI}\"");
        if !targetns.is_empty() {
            let _ = write!(result, " xmlns=\"{targetns}\"");
        }
    }
    if xmlschema.is_some() {
        if !targetns.is_empty() {
            let _ = write!(result, " xsi:schemaLocation=\"{targetns} #\"");
        } else {
            result.push_str(" xsi:noNamespaceSchemaLocation=\"#\"");
        }
    }
    result.push_str(">\n");
}

/// xml.c xmldata_root_element_end
pub fn root_element_end(result: &mut String, eltname: &str) {
    let _ = writeln!(result, "</{eltname}>");
}

/// xml.c xsd_schema_element_start
pub fn xsd_schema_element_start(result: &mut String, targetns: &str) {
    let _ = write!(result, "<xsd:schema\n    xmlns:xsd=\"{NAMESPACE_XSD}\"");
    if !targetns.is_empty() {
        let _ = write!(
            result,
            "\n    targetNamespace=\"{targetns}\"\n    elementFormDefault=\"qualified\""
        );
    }
    result.push_str(">\n\n");
}

/// xml.c xsd_schema_element_end
pub fn xsd_schema_element_end(result: &mut String) {
    result.push_str("</xsd:schema>");
}

/// xml.c map_multipart_sql_identifier_to_xml_name
pub fn multipart_name(
    a: Option<&str>,
    b: Option<&str>,
    c: Option<&str>,
    d: Option<&str>,
) -> String {
    let mut r = String::new();
    for (i, p) in [a, b, c, d].into_iter().flatten().enumerate() {
        if i > 0 {
            r.push('.');
        }
        r.push_str(&mapname(p, true, true));
    }
    r
}

/// xml.c map_sql_type_to_xml_name
pub fn type_to_xml_name(cat: &dyn TypeCatalog, typ: u32, typmod: i32) -> String {
    let sized = |base: &str| {
        if typmod == -1 {
            base.to_string()
        } else {
            format!("{base}_{}", typmod - VARHDRSZ)
        }
    };
    let timed = |base: &str| {
        if typmod == -1 {
            base.to_string()
        } else {
            format!("{base}_{typmod}")
        }
    };
    match typ {
        BPCHAR => sized("CHAR"),
        VARCHAR => sized("VARCHAR"),
        NUMERIC if typmod == -1 => "NUMERIC".into(),
        NUMERIC => format!(
            "NUMERIC_{}_{}",
            ((typmod - VARHDRSZ) >> 16) & 0xffff,
            (typmod - VARHDRSZ) & 0xffff
        ),
        INT4 => "INTEGER".into(),
        INT2 => "SMALLINT".into(),
        INT8 => "BIGINT".into(),
        FLOAT4 => "REAL".into(),
        FLOAT8 => "DOUBLE".into(),
        BOOL => "BOOLEAN".into(),
        TIME => timed("TIME"),
        TIMETZ => timed("TIME_WTZ"),
        TIMESTAMP => timed("TIMESTAMP"),
        TIMESTAMPTZ => timed("TIMESTAMP_WTZ"),
        DATE => "DATE".into(),
        XML => "XML".into(),
        _ => {
            let (domain, nsp, name) = cat.type_info(typ);
            multipart_name(
                Some(if domain { "Domain" } else { "UDT" }),
                Some(&cat.dbname()),
                Some(&nsp),
                Some(&name),
            )
        }
    }
}

/// xml.c map_sql_typecoll_to_xmlschema_types: `tupdescs` holds the type
/// OIDs of each descriptor's live columns.
pub fn typecoll_to_xmlschema_types(cat: &dyn TypeCatalog, tupdescs: &[Vec<u32>]) -> String {
    let mut unique: Vec<u32> = Vec::new();
    for t in tupdescs.iter().flatten() {
        if !unique.contains(t) {
            unique.push(*t);
        }
    }
    // add base types of domains (the list grows as we go)
    let mut i = 0;
    while i < unique.len() {
        let base = cat.base_type_and_typmod(unique[i]).0;
        if base != unique[i] && !unique.contains(&base) {
            unique.push(base);
        }
        i += 1;
    }
    let mut r = String::new();
    for t in unique {
        r.push_str(&type_to_xmlschema_type(cat, t, -1));
        r.push('\n');
    }
    r
}

/// xml.c map_sql_type_to_xmlschema_type
pub fn type_to_xmlschema_type(cat: &dyn TypeCatalog, typ: u32, typmod: i32) -> String {
    if typ == XML {
        return "<xsd:complexType mixed=\"true\">\n  <xsd:sequence>\n    <xsd:any name=\"element\" minOccurs=\"0\" maxOccurs=\"unbounded\" processContents=\"skip\"/>\n  </xsd:sequence>\n</xsd:complexType>\n".into();
    }
    let mut r = format!(
        "<xsd:simpleType name=\"{}\">\n",
        type_to_xml_name(cat, typ, typmod)
    );
    let restr = |base: &str, body: &str| {
        format!("  <xsd:restriction base=\"xsd:{base}\">\n{body}  </xsd:restriction>\n")
    };
    let fraction = |base: &str, pat: &str, tz: &str| {
        let digits = match typmod {
            -1 => r"(.\p{Nd}+)?".to_string(),
            0 => String::new(),
            n => format!(r".\p{{Nd}}{{{}}}", n - VARHDRSZ),
        };
        restr(
            base,
            &format!("    <xsd:pattern value=\"{pat}{digits}{tz}\"/>\n"),
        )
    };
    match typ {
        BPCHAR | VARCHAR | TEXT => {
            let body = if typmod != -1 {
                format!("    <xsd:maxLength value=\"{}\"/>\n", typmod - VARHDRSZ)
            } else {
                String::new()
            };
            r.push_str(&restr("string", &body));
        }
        BYTEA => r.push_str(&restr(
            if cat.xmlbinary_hex() {
                "hexBinary"
            } else {
                "base64Binary"
            },
            "",
        )),
        NUMERIC => {
            if typmod != -1 {
                r.push_str(&restr(
                    "decimal",
                    &format!(
                        "    <xsd:totalDigits value=\"{}\"/>\n    <xsd:fractionDigits value=\"{}\"/>\n",
                        ((typmod - VARHDRSZ) >> 16) & 0xffff,
                        (typmod - VARHDRSZ) & 0xffff
                    ),
                ));
            }
        }
        INT2 | INT4 | INT8 => {
            let (b, max, min) = match typ {
                INT2 => ("short", i16::MAX as i64, i16::MIN as i64),
                INT4 => ("int", i32::MAX as i64, i32::MIN as i64),
                _ => ("long", i64::MAX, i64::MIN),
            };
            r.push_str(&restr(
                b,
                &format!(
                    "    <xsd:maxInclusive value=\"{max}\"/>\n    <xsd:minInclusive value=\"{min}\"/>\n"
                ),
            ));
        }
        FLOAT4 => r.push_str("  <xsd:restriction base=\"xsd:float\"></xsd:restriction>\n"),
        FLOAT8 => r.push_str("  <xsd:restriction base=\"xsd:double\"></xsd:restriction>\n"),
        BOOL => r.push_str("  <xsd:restriction base=\"xsd:boolean\"></xsd:restriction>\n"),
        TIME | TIMETZ => {
            let tz = if typ == TIMETZ {
                r"(\+|-)\p{Nd}{2}:\p{Nd}{2}"
            } else {
                ""
            };
            r.push_str(&fraction("time", r"\p{Nd}{2}:\p{Nd}{2}:\p{Nd}{2}", tz));
        }
        TIMESTAMP | TIMESTAMPTZ => {
            let tz = if typ == TIMESTAMPTZ {
                r"(\+|-)\p{Nd}{2}:\p{Nd}{2}"
            } else {
                ""
            };
            r.push_str(&fraction(
                "dateTime",
                r"\p{Nd}{4}-\p{Nd}{2}-\p{Nd}{2}T\p{Nd}{2}:\p{Nd}{2}:\p{Nd}{2}",
                tz,
            ));
        }
        DATE => r.push_str(&restr(
            "date",
            "    <xsd:pattern value=\"\\p{Nd}{4}-\\p{Nd}{2}-\\p{Nd}{2}\"/>\n",
        )),
        _ => {
            if cat.type_info(typ).0 {
                let (bt, btm) = cat.base_type_and_typmod(typ);
                let _ = writeln!(
                    r,
                    "  <xsd:restriction base=\"{}\"/>",
                    type_to_xml_name(cat, bt, btm)
                );
            }
        }
    }
    r.push_str("</xsd:simpleType>\n");
    r
}

/// xml.c map_sql_table_to_xmlschema; `atts` are the live columns (name,
/// type), `table` the (schema, relation) names, `None` for a query or cursor.
pub fn table_to_xmlschema(
    cat: &dyn TypeCatalog,
    atts: &[(String, u32)],
    table: Option<(&str, &str)>,
    nulls: bool,
    tableforest: bool,
    targetns: &str,
) -> String {
    let (xmltn, tabletypename, rowtypename) = match table {
        Some((nsp, rel)) => {
            let db = cat.dbname();
            (
                mapname(rel, true, false),
                multipart_name(Some("TableType"), Some(&db), Some(nsp), Some(rel)),
                multipart_name(Some("RowType"), Some(&db), Some(nsp), Some(rel)),
            )
        }
        None => (
            (if tableforest { "row" } else { "table" }).to_string(),
            "TableType".to_string(),
            "RowType".to_string(),
        ),
    };
    let mut r = String::new();
    xsd_schema_element_start(&mut r, targetns);
    r.push_str(&typecoll_to_xmlschema_types(
        cat,
        &[atts.iter().map(|a| a.1).collect()],
    ));
    let _ = write!(
        r,
        "<xsd:complexType name=\"{rowtypename}\">\n  <xsd:sequence>\n"
    );
    for (name, typ) in atts {
        let _ = writeln!(
            r,
            "    <xsd:element name=\"{}\" type=\"{}\"{}></xsd:element>",
            mapname(name, true, false),
            type_to_xml_name(cat, *typ, -1),
            if nulls {
                " nillable=\"true\""
            } else {
                " minOccurs=\"0\""
            }
        );
    }
    r.push_str("  </xsd:sequence>\n</xsd:complexType>\n\n");
    if !tableforest {
        let _ = write!(
            r,
            "<xsd:complexType name=\"{tabletypename}\">\n  <xsd:sequence>\n    <xsd:element name=\"row\" type=\"{rowtypename}\" minOccurs=\"0\" maxOccurs=\"unbounded\"/>\n  </xsd:sequence>\n</xsd:complexType>\n\n"
        );
        let _ = write!(
            r,
            "<xsd:element name=\"{xmltn}\" type=\"{tabletypename}\"/>\n\n"
        );
    } else {
        let _ = write!(
            r,
            "<xsd:element name=\"{xmltn}\" type=\"{rowtypename}\"/>\n\n"
        );
    }
    xsd_schema_element_end(&mut r);
    r
}

/// xml.c map_sql_schema_to_xmlschema_types; `rels` are the relation names.
pub fn schema_to_xmlschema_types(
    dbname: &str,
    nspname: &str,
    rels: &[String],
    tableforest: bool,
) -> String {
    let xmlsn = mapname(nspname, true, false);
    let schematypename = multipart_name(Some("SchemaType"), Some(dbname), Some(nspname), None);
    let mut r = format!("<xsd:complexType name=\"{schematypename}\">\n");
    r.push_str(if tableforest {
        "  <xsd:sequence>\n"
    } else {
        "  <xsd:all>\n"
    });
    for relname in rels {
        let xmltn = mapname(relname, true, false);
        let tn = multipart_name(
            Some(if tableforest { "RowType" } else { "TableType" }),
            Some(dbname),
            Some(nspname),
            Some(relname),
        );
        if !tableforest {
            let _ = writeln!(r, "    <xsd:element name=\"{xmltn}\" type=\"{tn}\"/>");
        } else {
            let _ = writeln!(
                r,
                "    <xsd:element name=\"{xmltn}\" type=\"{tn}\" minOccurs=\"0\" maxOccurs=\"unbounded\"/>"
            );
        }
    }
    r.push_str(if tableforest {
        "  </xsd:sequence>\n"
    } else {
        "  </xsd:all>\n"
    });
    r.push_str("</xsd:complexType>\n\n");
    let _ = write!(
        r,
        "<xsd:element name=\"{xmlsn}\" type=\"{schematypename}\"/>\n\n"
    );
    r
}

/// xml.c map_sql_catalog_to_xmlschema_types
pub fn catalog_to_xmlschema_types(dbname: &str, nspnames: &[String]) -> String {
    let xmlcn = mapname(dbname, true, false);
    let ctn = multipart_name(Some("CatalogType"), Some(dbname), None, None);
    let mut r = format!("<xsd:complexType name=\"{ctn}\">\n  <xsd:all>\n");
    for n in nspnames {
        let stn = multipart_name(Some("SchemaType"), Some(dbname), Some(n), None);
        let _ = writeln!(
            r,
            "    <xsd:element name=\"{}\" type=\"{stn}\"/>",
            mapname(n, true, false)
        );
    }
    r.push_str("  </xsd:all>\n</xsd:complexType>\n\n");
    let _ = write!(r, "<xsd:element name=\"{xmlcn}\" type=\"{ctn}\"/>\n\n");
    r
}

/// xml.c SPI_sql_row_to_xmlelement; `cols` are (column name, mapped value).
pub fn row_to_xmlelement(
    result: &mut String,
    tablename: Option<&str>,
    cols: &[(&str, Option<String>)],
    nulls: bool,
    tableforest: bool,
    targetns: &str,
    top_level: bool,
) {
    let xmltn = match tablename {
        Some(t) => mapname(t, true, false),
        None => (if tableforest { "row" } else { "table" }).to_string(),
    };
    if tableforest {
        root_element_start(result, &xmltn, None, targetns, top_level);
    } else {
        result.push_str("<row>\n");
    }
    for (name, v) in cols {
        let colname = mapname(name, true, false);
        match v {
            None if nulls => {
                let _ = writeln!(result, "  <{colname} xsi:nil=\"true\"/>");
            }
            None => {}
            Some(v) => {
                let _ = writeln!(result, "  <{colname}>{v}</{colname}>");
            }
        }
    }
    if tableforest {
        root_element_end(result, &xmltn);
        result.push('\n');
    } else {
        result.push_str("</row>\n\n");
    }
}
