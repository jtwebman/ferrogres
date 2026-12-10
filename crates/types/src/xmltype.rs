//! The xml type's I/O (src/backend/utils/adt/xml.c xml_in/xml_out/
//! xml_recv/xml_send); the parsing itself is the `xml` crate.

use crate::{DateTimeConfig, Datum, OutputConfig, TypeIo, text};
use errors::Result;

fn option(dt: &DateTimeConfig) -> xml::XmlOption {
    if dt.xmloption_document {
        xml::XmlOption::Document
    } else {
        xml::XmlOption::Content
    }
}

/// matches xml.c xml_in: the text, once it parses as `xmloption` says.
pub fn xml_in(s: &str, dt: &DateTimeConfig) -> Result<Datum> {
    let mut w = Vec::new();
    let r = xml::parse(s, option(dt), true, &mut w);
    dt.warnings.lock().unwrap().extend(w);
    r.map(|_| Datum::from_bytes(s.as_bytes()))
}

fn xml_out(d: &Datum, _: &OutputConfig) -> String {
    xml::out(&text::textout(d.as_bytes()))
}

/// matches xml.c xml_recv
// ponytail: the input is taken as UTF-8 whatever its declaration says, and
// parsed as CONTENT (recv sees no session settings).
fn xml_recv(b: &mut &[u8], _: i32) -> Result<Datum> {
    let raw = std::mem::take(b);
    let s = String::from_utf8_lossy(raw);
    xml_in(&s, &DateTimeConfig::default())
}

pub(crate) fn io() -> TypeIo {
    TypeIo {
        input: |s, _| xml_in(s, &DateTimeConfig::default()),
        output: xml_out,
        recv: xml_recv,
        send: |d| xml_out(d, &OutputConfig::default()).into_bytes(),
        input_cx: Some(|s, _, dt| xml_in(s, dt)),
        output_cx: None,
    }
}
